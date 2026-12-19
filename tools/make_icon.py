# Regenerates the app icon: python3 tools/make_icon.py <out-dir>
# then copy app.ico to windows/, icon.png and icon-*.rgba to assets/, and the
# msix/ folder's PNGs to windows/msix/Assets/. The store/ folder holds the
# Microsoft Store listing images (windows/msix/store-listing/, uploaded in
# Partner Center).
# Draws a monitor showing a sunset wallpaper, with three desktop icons on it.
import math, os, sys
from PIL import Image, ImageDraw, ImageFilter, ImageFont

S = 1024  # draw big, scale down for each size

def lerp(a, b, t): return tuple(int(a[i] + (b[i] - a[i]) * t) for i in range(len(a)))

def vgrad(w, h, stops):
    img = Image.new("RGBA", (w, h))
    d = ImageDraw.Draw(img)
    for y in range(h):
        t = y / max(1, h - 1)
        for i in range(len(stops) - 1):
            (t0, c0), (t1, c1) = stops[i], stops[i + 1]
            if t0 <= t <= t1:
                c = lerp(c0, c1, (t - t0) / (t1 - t0)); break
        d.line([(0, y), (w, y)], fill=(*c, 255))
    return img

def scene(w, h):
    """A sunset landscape: the 'wallpaper'."""
    img = vgrad(w, h, [(0, (40, 30, 110)), (0.45, (190, 80, 160)), (0.7, (255, 160, 110)), (1, (255, 200, 140))])
    d = ImageDraw.Draw(img)
    # sun
    cx, cy, r = int(w * 0.62), int(h * 0.58), int(h * 0.17)
    glow = Image.new("RGBA", (w, h), (0, 0, 0, 0))
    ImageDraw.Draw(glow).ellipse((cx - r * 2, cy - r * 2, cx + r * 2, cy + r * 2), fill=(255, 220, 160, 120))
    img = Image.alpha_composite(img, glow.filter(ImageFilter.GaussianBlur(h * 0.08)))
    ImageDraw.Draw(img).ellipse((cx - r, cy - r, cx + r, cy + r), fill=(255, 236, 190, 255))
    # mountains
    for (base, amp, col, phase) in [(0.70, 0.16, (88, 52, 140), 0.3), (0.82, 0.10, (52, 32, 98), 1.7)]:
        layer = Image.new("RGBA", (w, h), (0, 0, 0, 0))
        pts = [(0, h)]
        for i in range(0, w + 1, 4):
            x = i / w
            y = base - amp * (0.6 * abs(math.sin(x * 3.1 + phase)) + 0.4 * abs(math.sin(x * 7.3 + phase * 2)))
            pts.append((i, h * y))
        pts.append((w, h))
        ImageDraw.Draw(layer).polygon(pts, fill=(*col, 255))
        img = Image.alpha_composite(img, layer)
    return img

def monitor(with_icons=True, badge=False):
    img = Image.new("RGBA", (S, S), (0, 0, 0, 0))
    d = ImageDraw.Draw(img)
    # stand
    d.rounded_rectangle((S*0.40, S*0.74, S*0.60, S*0.86), radius=S*0.02, fill=(96, 104, 132, 255))
    d.rounded_rectangle((S*0.28, S*0.84, S*0.72, S*0.90), radius=S*0.03, fill=(118, 126, 156, 255))
    # bezel
    x0, y0, x1, y1 = S*0.06, S*0.14, S*0.94, S*0.78
    shadow = Image.new("RGBA", (S, S), (0, 0, 0, 0))
    ImageDraw.Draw(shadow).rounded_rectangle((x0, y0 + S*0.02, x1, y1 + S*0.02), radius=S*0.06, fill=(0, 0, 0, 90))
    img = Image.alpha_composite(img, shadow.filter(ImageFilter.GaussianBlur(S*0.02)))
    d = ImageDraw.Draw(img)
    d.rounded_rectangle((x0, y0, x1, y1), radius=S*0.06, fill=(58, 64, 86, 255), outline=(140, 148, 180, 255), width=int(S*0.008))
    # screen
    m = S * 0.035
    sx0, sy0, sx1, sy1 = int(x0 + m), int(y0 + m), int(x1 - m), int(y1 - m)
    sw, sh = sx1 - sx0, sy1 - sy0
    scr = scene(sw, sh)
    if with_icons:
        sd = ImageDraw.Draw(scr)
        ic = int(sh * 0.11)
        for row in range(3):
            x, y = int(sw*0.06), int(sh*0.08 + row * ic * 1.55)
            sd.rounded_rectangle((x, y, x + ic, y + ic), radius=ic*0.25, fill=(255, 255, 255, 215))
    mask = Image.new("L", (sw, sh), 0)
    ImageDraw.Draw(mask).rounded_rectangle((0, 0, sw, sh), radius=S*0.03, fill=255)
    img.paste(scr, (sx0, sy0), mask)
    if badge:
        d = ImageDraw.Draw(img)
        bx, by, br = S*0.80, S*0.70, S*0.15
        d.ellipse((bx-br, by-br, bx+br, by+br), fill=(255, 255, 255, 255))
        d.ellipse((bx-br*0.84, by-br*0.84, bx+br*0.84, by+br*0.84), fill=(110, 70, 230, 255))
        t = br * 0.42
        d.polygon([(bx - t*0.7, by - t), (bx - t*0.7, by + t), (bx + t, by)], fill=(255, 255, 255, 255))
    return img


big = monitor(with_icons=True, badge=False)
out = sys.argv[1]
big.resize((256, 256), Image.LANCZOS).save(f"{out}/icon.png")
sizes = [16, 20, 24, 32, 40, 48, 64, 128, 256]
big.resize((256, 256), Image.LANCZOS).save(f"{out}/app.ico", sizes=[(s, s) for s in sizes])
for s in (32, 64):
    open(f"{out}/icon-{s}.rgba", "wb").write(big.resize((s, s), Image.LANCZOS).tobytes())

# MSIX package logos (windows/msix/Assets), at the sizes the manifest names.
os.makedirs(f"{out}/msix", exist_ok=True)
for name, size in [("StoreLogo", 50), ("Square44x44Logo", 44), ("Square71x71Logo", 71),
                   ("Square150x150Logo", 150), ("Square310x310Logo", 310)]:
    big.resize((size, size), Image.LANCZOS).save(f"{out}/msix/{name}.png")
wide = Image.new("RGBA", (310, 150), (0, 0, 0, 0))
wide.paste(big.resize((140, 140), Image.LANCZOS), (85, 5))
wide.save(f"{out}/msix/Wide310x150Logo.png")

# Microsoft Store listing images.
def font(size):
    for path in ["/usr/share/fonts/opentype/inter/Inter-Bold.otf",
                 "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf",
                 "C:/Windows/Fonts/segoeuib.ttf"]:
        if os.path.exists(path):
            return ImageFont.truetype(path, size)
    return ImageFont.load_default()

def backdrop(w, h):
    return vgrad(w, h, [(0, (24, 20, 58)), (0.6, (52, 34, 104)), (1, (96, 52, 140))])

def centered_text(img, y, text, size, fill):
    d = ImageDraw.Draw(img)
    f = font(size)
    box = d.textbbox((0, 0), text, font=f)
    d.text(((img.width - (box[2] - box[0])) / 2 - box[0], y), text, font=f, fill=fill)

os.makedirs(f"{out}/store", exist_ok=True)
big.resize((300, 300), Image.LANCZOS).save(f"{out}/store/app-tile-icon-300x300.png")
box = backdrop(1080, 1080)
box.alpha_composite(big.resize((640, 640), Image.LANCZOS), (220, 150))
centered_text(box, 800, "WebWallpaper", 112, (255, 255, 255, 255))
box.convert("RGB").save(f"{out}/store/box-art-1080x1080.png")
poster = backdrop(720, 1080)
poster.alpha_composite(big.resize((560, 560), Image.LANCZOS), (80, 200))
centered_text(poster, 760, "WebWallpaper", 84, (255, 255, 255, 255))
centered_text(poster, 870, "Live wallpapers for your desktop", 36, (220, 210, 255, 255))
poster.convert("RGB").save(f"{out}/store/poster-720x1080.png")
