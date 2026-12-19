# Regenerates the app icon: python3 tools/make_icon.py <out-dir>
# then copy app.ico to windows/, icon.png and icon-*.rgba to assets/, and the
# msix/ folder's PNGs to windows/msix/Assets/.
# Draws the WebWallpaper icon: a rounded tile with an indigo-to-violet sky,
# a soft glowing orb and two light "wave" bands, like a live wallpaper.
import math, sys
from PIL import Image, ImageDraw, ImageFilter

S = 1024  # draw big, scale down for each size

def lerp(a, b, t): return tuple(int(a[i] + (b[i] - a[i]) * t) for i in range(len(a)))

def tile():
    img = Image.new("RGBA", (S, S), (0, 0, 0, 0))
    # background gradient, top-left to bottom-right
    grad = Image.new("RGBA", (S, S))
    px = grad.load()
    c1, c2, c3 = (32, 46, 120), (74, 92, 230), (150, 84, 245)
    for y in range(S):
        for x in range(S):
            t = (x * 0.45 + y * 0.55) / S
            px[x, y] = (*(lerp(c1, c2, t / 0.6) if t < 0.6 else lerp(c2, c3, (t - 0.6) / 0.4)), 255)
    # glowing orb
    glow = Image.new("RGBA", (S, S), (0, 0, 0, 0))
    gd = ImageDraw.Draw(glow)
    cx, cy, r = int(S * 0.66), int(S * 0.34), int(S * 0.15)
    gd.ellipse((cx - r * 2, cy - r * 2, cx + r * 2, cy + r * 2), fill=(255, 210, 255, 110))
    glow = glow.filter(ImageFilter.GaussianBlur(S * 0.06))
    grad = Image.alpha_composite(grad, glow)
    orb = Image.new("RGBA", (S, S), (0, 0, 0, 0))
    ImageDraw.Draw(orb).ellipse((cx - r, cy - r, cx + r, cy + r), fill=(255, 236, 250, 255))
    grad = Image.alpha_composite(grad, orb)
    # two wave bands across the lower half
    for (base, amp, thick, alpha, phase) in [(0.66, 0.045, 0.10, 120, 0.0), (0.80, 0.05, 0.12, 200, 1.4)]:
        band = Image.new("RGBA", (S, S), (0, 0, 0, 0))
        bd = ImageDraw.Draw(band)
        pts_top, pts_bot = [], []
        for i in range(0, S + 1, 8):
            y = S * (base + amp * math.sin(i / S * 2 * math.pi * 1.1 + phase))
            pts_top.append((i, y))
            pts_bot.append((i, y + S * thick))
        bd.polygon(pts_top + pts_bot[::-1], fill=(220, 235, 255, alpha))
        band = band.filter(ImageFilter.GaussianBlur(S * 0.004))
        grad = Image.alpha_composite(grad, band)
    # rounded-square mask
    mask = Image.new("L", (S, S), 0)
    m = int(S * 0.04)
    ImageDraw.Draw(mask).rounded_rectangle((m, m, S - m, S - m), radius=int(S * 0.22), fill=255)
    img.paste(grad, (0, 0), mask)
    # subtle inner highlight on the top edge
    hl = Image.new("RGBA", (S, S), (0, 0, 0, 0))
    ImageDraw.Draw(hl).rounded_rectangle((m, m, S - m, S - m), radius=int(S * 0.22), outline=(255, 255, 255, 60), width=int(S * 0.012))
    hl.putalpha(Image.eval(hl.getchannel("A"), lambda a: a))
    img = Image.alpha_composite(img, hl)
    return img

big = tile()
out = sys.argv[1]
big.resize((256, 256), Image.LANCZOS).save(f"{out}/icon.png")
sizes = [16, 20, 24, 32, 40, 48, 64, 128, 256]
big.resize((256, 256), Image.LANCZOS).save(f"{out}/app.ico", sizes=[(s, s) for s in sizes])
for s in (32, 64):
    open(f"{out}/icon-{s}.rgba", "wb").write(big.resize((s, s), Image.LANCZOS).tobytes())


# MSIX package logos (windows/msix/Assets), at the sizes the manifest names.
import os
os.makedirs(f"{out}/msix", exist_ok=True)
for name, size in [("StoreLogo", 50), ("Square44x44Logo", 44), ("Square71x71Logo", 71),
                   ("Square150x150Logo", 150), ("Square310x310Logo", 310)]:
    big.resize((size, size), Image.LANCZOS).save(f"{out}/msix/{name}.png")
wide = Image.new("RGBA", (310, 150), (0, 0, 0, 0))
wide.paste(big.resize((120, 120), Image.LANCZOS), (95, 15))
wide.save(f"{out}/msix/Wide310x150Logo.png")
