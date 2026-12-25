#!/usr/bin/env python3
"""Make the H.264 streams rustytsc-video-test decodes: a desktop with scrolling text beside
moving colours, as a server sends it, in AVC420 and in AVC444v2 (MS-RDPEGFX 3.3.8.3.3: a
picture of the brightness, then one of the colours it leaves out, in one stream).
Usage: video-test-streams.py <new directory>. Needs numpy, Pillow and ffmpeg."""
import subprocess
import sys

import numpy as np
from PIL import Image, ImageDraw, ImageFont

FONT = "/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf"


def page(w, h):
    img = Image.new("RGB", (w, h), (250, 250, 250))
    d, font = ImageDraw.Draw(img), ImageFont.truetype(FONT, 18)
    colours = [(20, 20, 20), (180, 30, 30), (20, 90, 180), (20, 130, 60)]
    words = "fn main let mut frame = decode ( packet ) ? ; // copy the picture back 0123456789".split()
    for i, y in enumerate(range(0, h, 24)):
        line = " ".join(words[(i * 7 + k * 5) % len(words)] for k in range(w // 60))
        d.text((8, y), line, fill=colours[i % 4], font=font)
    return np.asarray(img)


def frames(w, h, n):
    half = w // 2
    text = page(half, h * 2)
    yy, xx = np.mgrid[0:h, 0:w - half].astype(np.float32)
    for i in range(n):
        a = i * 2 * np.pi / n
        moving = np.stack([127 + 120 * np.sin(xx / 90 + a), 127 + 120 * np.sin(yy / 70 - a), 127 + 120 * np.sin((xx + yy) / 110 + 2 * a)], -1)
        yield np.concatenate([text[i * 12:i * 12 + h], moving.astype(np.uint8)], 1)


def yuv(rgb):
    r, g, b = (rgb[..., i].astype(np.int32) for i in range(3))
    y = (54 * r + 183 * g + 18 * b) >> 8
    u = ((-29 * r - 99 * g + 128 * b) >> 8) + 128
    v = ((128 * r - 116 * g - 12 * b) >> 8) + 128
    return [p.clip(0, 255) for p in (y, u, v)]


def pictures(rgb):
    y, u, v = yuv(rgb)
    mean = lambda c: (c[::2, ::2] + c[1::2, ::2] + c[::2, 1::2] + c[1::2, 1::2]) >> 2
    main = [y, mean(u), mean(v)]
    side = np.concatenate
    aux = [side([u[:, 1::2], v[:, 1::2]], 1), side([u[1::2, ::4], v[1::2, ::4]], 1), side([u[1::2, 2::4], v[1::2, 2::4]], 1)]
    return [b"".join(p.astype(np.uint8).tobytes() for p in planes) for planes in (main, aux)]


def main(out):
    for w, h, n in ((2560, 1440, 48), (3840, 2160, 24)):
        encoders = []
        for name in ("avc420", "avc444"):
            encoders.append(subprocess.Popen(
                ["ffmpeg", "-v", "error", "-y", "-f", "rawvideo", "-pix_fmt", "yuv420p", "-s", f"{w}x{h}", "-r", "60", "-i", "-",
                 "-c:v", "libx264", "-preset", "veryfast", "-tune", "zerolatency", "-profile:v", "high", "-crf", "24", "-bf", "0", "-refs", "2",
                 "-g", "9999", "-x264-params", "aud=1:scenecut=0:sliced-threads=0:slices=1", "-f", "h264", f"{out}/{name}-{h}.h264"], stdin=subprocess.PIPE))
        for f in frames(w, h, n):
            luma, chroma = pictures(f)
            encoders[0].stdin.write(luma)
            encoders[1].stdin.write(luma + chroma)
        for e in encoders:
            e.stdin.close()
            if e.wait():
                sys.exit("ffmpeg failed")


main(sys.argv[1])
