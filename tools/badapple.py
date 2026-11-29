#!/usr/bin/env python3
"""Turns a video into the frame stream `badapple` plays on the 128x64 SSD1306.

    tools/badapple.py <video> [out] [--fps N]

Needs ffmpeg. The output (default core/assets/badapple.bin, which git ignores) is

    "BAPL"  u16 frame count (LE)  u8 fps  u8 reserved
    then for every frame, its XOR against the previous frame (the first against black),
    1024 bytes in the SSD1306 page order (8 pages of 128 columns, bit 0 the top row),
    coded as tokens until the frame's 1024 bytes are covered:
      0x00..0x3F  n+1 bytes unchanged
      0x40..0x7F  n-0x3F bytes that all flip (0xFF)
      0x80..0xFF  n-0x7F bytes follow as they are
"""

import os
import subprocess
import sys

W, H = 128, 64


def frames(path, fps):
    # Keep the 4:3 picture whole: scale to 64 rows, pad the sides black.
    vf = f"fps={fps},scale=-2:{H}:flags=area,pad={W}:{H}:(ow-iw)/2:0:black,format=gray"
    cmd = ["ffmpeg", "-loglevel", "error", "-i", path, "-vf", vf, "-f", "rawvideo", "-"]
    p = subprocess.Popen(cmd, stdout=subprocess.PIPE)
    while True:
        raw = p.stdout.read(W * H)
        if len(raw) < W * H:
            break
        fb = bytearray(W * H // 8)
        for y in range(H):
            row = raw[y * W : (y + 1) * W]
            bit = 1 << (y & 7)
            base = (y >> 3) * W
            for x in range(W):
                if row[x] >= 128:
                    fb[base + x] |= bit
        yield bytes(fb)
    p.wait()


def encode(diff):
    out = bytearray()
    i, n = 0, len(diff)
    while i < n:
        j = i
        if diff[i] == 0:
            while j < n and j - i < 64 and diff[j] == 0:
                j += 1
            out.append(j - i - 1)
        elif diff[i] == 0xFF and i + 1 < n and diff[i + 1] == 0xFF:
            while j < n and j - i < 64 and diff[j] == 0xFF:
                j += 1
            out.append(0x40 + j - i - 1)
        else:
            # Literal bytes until a run of two zeros or two 0xFF starts (a lone one is cheaper inline).
            while j < n and j - i < 128:
                if j + 1 < n and diff[j] == diff[j + 1] and diff[j] in (0, 0xFF):
                    break
                j += 1
            out.append(0x80 + j - i - 1)
            out += diff[i:j]
        i = j
    return out


def main():
    args = [a for a in sys.argv[1:] if not a.startswith("--")]
    fps = 30
    if "--fps" in sys.argv:
        fps = int(sys.argv[sys.argv.index("--fps") + 1])
        args.remove(str(fps))
    if not args:
        sys.exit(__doc__)
    here = os.path.dirname(os.path.abspath(__file__))
    out_path = args[1] if len(args) > 1 else os.path.join(here, "..", "core", "assets", "badapple.bin")

    body = bytearray()
    prev = bytes(W * H // 8)
    count = 0
    for fb in frames(args[0], fps):
        body += encode(bytes(a ^ b for a, b in zip(fb, prev)))
        prev = fb
        count += 1
    if count > 0xFFFF:
        sys.exit("too many frames")
    os.makedirs(os.path.dirname(os.path.abspath(out_path)), exist_ok=True)
    with open(out_path, "wb") as f:
        f.write(b"BAPL" + count.to_bytes(2, "little") + bytes([fps, 0]) + body)
    print(f"{count} frames at {fps} fps, {len(body) + 8} bytes ({(len(body) + 8) / 1024:.0f} KB) -> {out_path}")


if __name__ == "__main__":
    main()
