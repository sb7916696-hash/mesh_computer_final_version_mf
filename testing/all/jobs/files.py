import os
from common import who, spend
os.makedirs("out/many", exist_ok=True)
for n in range(500):
    with open(f"out/many/{n}.txt", "w") as f: f.write(str(n * n))
spend(5); print("files", 500); who()
