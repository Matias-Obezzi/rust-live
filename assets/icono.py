"""Dibuja los íconos de la app y arma icono.res, que build.rs pega en el .exe. Necesita Pillow y el SDK de Windows.
Correr desde esta carpeta, solo si cambia el dibujo: python icono.py"""
import glob, math, os, subprocess
from PIL import Image, ImageDraw

SIZES = [16, 20, 24, 32, 40, 48, 64, 128, 256]

def draw(size, top, bottom):
    k = 8 * size  # grande y después achicado: bordes suaves
    grad = Image.new("RGB", (1, k))
    for y in range(k):
        grad.putpixel((0, y), tuple(round(a + (b - a) * y / k) for a, b in zip(top, bottom)))
    back = Image.new("L", (k, k))
    pad = 0 if size <= 24 else 0.03
    ImageDraw.Draw(back).rounded_rectangle([k * pad, k * pad, k * (1 - pad) - 1, k * (1 - pad) - 1], k * 0.23, 255)
    # un engranaje (Rust) con un play adentro (Live); chico, con menos dientes y trazo más grueso
    small = size <= 24
    glyph = Image.new("L", (k, k))
    d = ImageDraw.Draw(glyph)
    c, r, teeth = k / 2, k * (0.335 if small else 0.315), 8 if small else 12
    for i in range(teeth):
        a, w = 2 * math.pi * i / teeth, math.pi / teeth * (0.5 if small else 0.52)
        out = r + k * (0.085 if small else 0.065)
        pts = [(r * 0.95, -w * 1.25), (out, -w * 0.8), (out, w * 0.8), (r * 0.95, w * 1.25)]
        d.polygon([(c + q * math.cos(a + b), c + q * math.sin(a + b)) for q, b in pts], 255)
    d.ellipse([c - r, c - r, c + r, c + r], 255)
    q = r * (0.72 if small else 0.76)
    d.ellipse([c - q, c - q, c + q, c + q], 0)
    t = q * (0.78 if small else 0.66)
    d.polygon([(c + t * math.cos(a) + k * 0.012, c + t * math.sin(a)) for a in (0, 2 * math.pi / 3, -2 * math.pi / 3)], 255)
    im = Image.composite(Image.new("RGB", (k, k), "white"), grad.resize((k, k)), glyph)
    im.putalpha(back)
    return im.resize((size, size), Image.LANCZOS)

COLORS = {  # 1: la app y el delay prendido. 2: sin delay. 3: activándose
    "app": ((0xA7, 0x7B, 0xFF), (0x5B, 0x2B, 0xD9)),
    "sin-delay": ((0x3D, 0xDC, 0x97), (0x0B, 0x8A, 0x5A)),
    "activando": ((0xFF, 0xC2, 0x3D), (0xD9, 0x77, 0x06)),
}
if __name__ == "__main__":
    for name, (a, b) in COLORS.items():
        all_ = [draw(s, a, b) for s in SIZES]
        all_[-1].save(name + ".ico", sizes=[(s, s) for s in SIZES], append_images=all_[:-1])
    draw(64, *COLORS["app"]).save("app.png")
    with open("icono.rc", "w") as f:
        f.writelines(f'{i} ICON "{n}.ico"\n' for i, n in enumerate(COLORS, 1))
    rc = sorted(glob.glob(r"C:\Program Files (x86)\Windows Kits\10\bin\*\x64\rc.exe"))[-1]
    subprocess.run([rc, "/nologo", "/fo", "icono.res", "icono.rc"], check=True)
    for f in ["icono.rc"] + [n + ".ico" for n in COLORS]:
        os.remove(f)  # ya quedaron adentro de icono.res
