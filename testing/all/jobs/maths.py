import numpy, scipy.linalg
from common import who
r = numpy.random.default_rng(1); a = r.random((3000, 3000)); b = r.random(3000)
for _ in range(6): x = scipy.linalg.solve(a, b)
print("solved", bool(numpy.allclose(a @ x, b))); who()
