import sys
from common import who, spend
spend(8); who(); print("this is the error text", file=sys.stderr); sys.exit(3)
