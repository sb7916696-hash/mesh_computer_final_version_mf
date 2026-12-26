import csv
from common import who
total = rows = 0
with open("out/data.csv", newline="") as f:
    for row in csv.reader(f): total += int(row[1]); rows += 1
print("rows", rows, "total", total); who()
