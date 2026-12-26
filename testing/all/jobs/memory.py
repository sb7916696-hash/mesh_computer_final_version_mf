import numpy
from common import who, spend
big = numpy.ones(3 * 1024**3 // 8); big += 1
spend(5)
print("GB", big.nbytes / 1024**3, "sum", int(big.sum())); who()
