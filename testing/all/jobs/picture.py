from PIL import Image, ImageFilter
from common import who
im = Image.effect_mandelbrot((4000, 3000), (-2, -1.2, 1, 1.2), 200).convert("RGB")
for _ in range(4): im = im.filter(ImageFilter.GaussianBlur(8))
im.save("out/picture.jpg"); print("saved", im.size); who()
