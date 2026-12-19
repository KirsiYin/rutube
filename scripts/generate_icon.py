#!/usr/bin/env python3
"""Generates a crisp macOS AppIcon.icns for RuTube from assets/AppIcon.png (or procedural fallback)."""

import math
import os
import shutil
import struct
import subprocess
import sys
import tempfile
import zlib

Point2D = tuple[float, float]

ICNS_SIZES = (16, 32, 64, 128, 256, 512, 1024)
ICNS_ENTRIES = (
    (b"icp4", 16),
    (b"icp5", 32),
    (b"icp6", 64),
    (b"ic07", 128),
    (b"ic08", 256),
    (b"ic09", 512),
    (b"ic10", 1024),
    (b"ic11", 32),
    (b"ic12", 64),
    (b"ic13", 256),
    (b"ic14", 512),
)


def encode_png(width: int, height: int, rgba: bytes) -> bytes:
    def chunk(tag: bytes, data: bytes) -> bytes:
        crc = zlib.crc32(tag + data) & 0xFFFFFFFF
        return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", crc)

    raw = bytearray()
    stride = width * 4
    for y in range(height):
        raw.append(0)
        raw.extend(rgba[y * stride : (y + 1) * stride])

    ihdr = struct.pack(">IIBBBBB", width, height, 8, 6, 0, 0, 0)
    return (
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", ihdr)
        + chunk(b"IDAT", zlib.compress(bytes(raw), level=6))
        + chunk(b"IEND", b"")
    )


def point_in_triangle(pt: Point2D, a: Point2D, b: Point2D, c: Point2D) -> bool:
    px, py = pt
    ax, ay = a
    bx, by = b
    cx, cy = c
    d1 = (px - bx) * (ay - by) - (ax - bx) * (py - by)
    d2 = (px - cx) * (by - cy) - (bx - cx) * (py - cy)
    d3 = (px - ax) * (cy - ay) - (cx - ax) * (py - ay)
    has_neg = (d1 < 0) or (d2 < 0) or (d3 < 0)
    has_pos = (d1 > 0) or (d2 > 0) or (d3 > 0)
    return not (has_neg and has_pos)


def render_fallback_rgba(size: int) -> bytes:
    buf = bytearray(size * size * 4)
    half = size / 2.0
    inner_half = half - size * 0.08
    radius = size * 0.21
    t1: Point2D = (size * 0.40, size * 0.30)
    t2: Point2D = (size * 0.40, size * 0.70)
    t3: Point2D = (size * 0.72, size * 0.50)

    for y in range(size):
        dy = abs((y + 0.5) - half) - (inner_half - radius)
        ny = (y + 0.5) / size
        row_off = y * size * 4
        for x in range(size):
            dx = abs((x + 0.5) - half) - (inner_half - radius)
            dist = math.hypot(max(dx, 0.0), max(dy, 0.0)) + min(max(dx, dy), 0.0) - radius
            if dist > 1.0:
                continue
            alpha = max(0.0, min(1.0, 0.5 - dist))
            grad = 0.55 * ((x + 0.5) / size) + 0.45 * ny
            r = int(28 + 18 * (1.0 - grad))
            g = int(28 + 16 * (1.0 - grad))
            b = int(32 + 18 * (1.0 - grad))
            if point_in_triangle((x + 0.5, y + 0.5), t1, t2, t3):
                r, g, b = 228, 42, 54
            idx = row_off + x * 4
            buf[idx : idx + 4] = bytes((r, g, b, int(alpha * 255)))
    return bytes(buf)


def downsample_half(src: bytes, src_size: int) -> bytes:
    dst_size = src_size // 2
    dst = bytearray(dst_size * dst_size * 4)
    for y in range(dst_size):
        row0 = (y * 2) * src_size * 4
        row1 = (y * 2 + 1) * src_size * 4
        drow = y * dst_size * 4
        for x in range(dst_size):
            p00 = row0 + (x * 2) * 4
            p10 = p00 + 4
            p01 = row1 + (x * 2) * 4
            p11 = p01 + 4
            di = drow + x * 4
            for c in range(4):
                dst[di + c] = (src[p00 + c] + src[p10 + c] + src[p01 + c] + src[p11 + c]) >> 2
    return bytes(dst)


def build_pngs_from_source(source_png: str) -> dict[int, bytes]:
    sips_bin = shutil.which("sips") or "/usr/bin/sips"
    with tempfile.TemporaryDirectory(prefix="rutube_icns_") as tmpdir:
        png_by_size: dict[int, bytes] = {}
        for sz in ICNS_SIZES:
            out_path = os.path.join(tmpdir, f"icon_{sz}.png")
            subprocess.run(
                [sips_bin, "-s", "format", "png", "-z", str(sz), str(sz), source_png, "--out", out_path],
                check=True,
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
            )
            with open(out_path, "rb") as f:
                png_by_size[sz] = f.read()
        return png_by_size


def build_fallback_pngs() -> dict[int, bytes]:
    cur_rgba = render_fallback_rgba(1024)
    png_by_size: dict[int, bytes] = {1024: encode_png(1024, 1024, cur_rgba)}
    for sz in (512, 256, 128, 64, 32, 16):
        cur_rgba = downsample_half(cur_rgba, sz * 2)
        png_by_size[sz] = encode_png(sz, sz, cur_rgba)
    return png_by_size


def write_icns(output_icns: str, png_by_size: dict[int, bytes]) -> None:
    body = bytearray()
    for tag, sz in ICNS_ENTRIES:
        png = png_by_size[sz]
        body.extend(tag)
        body.extend(struct.pack(">I", len(png) + 8))
        body.extend(png)

    os.makedirs(os.path.dirname(output_icns), exist_ok=True)
    with open(output_icns, "wb") as f:
        f.write(b"icns")
        f.write(struct.pack(">I", len(body) + 8))
        f.write(body)


def main() -> None:
    if len(sys.argv) not in (2, 3):
        print(f"Usage: {sys.argv[0]} <output.icns> [source.png]", file=sys.stderr)
        sys.exit(1)

    output_icns = os.path.abspath(sys.argv[1])
    repo_root = os.path.abspath(os.path.join(os.path.dirname(__file__), ".."))
    default_src = os.path.join(repo_root, "assets", "AppIcon.png")
    source_png = os.path.abspath(sys.argv[2]) if len(sys.argv) == 3 else default_src

    if os.path.isfile(source_png) and os.path.exists("/usr/bin/sips"):
        png_by_size = build_pngs_from_source(source_png)
    else:
        png_by_size = build_fallback_pngs()

    write_icns(output_icns, png_by_size)


if __name__ == "__main__":
    main()
