import sys
from common import who, spend
spend(6); lines = sys.stdin.read().splitlines()
print("lines", len(lines), "last", lines[-1]); who()
