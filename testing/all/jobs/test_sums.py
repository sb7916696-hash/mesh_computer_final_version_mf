import unittest
from common import primes, who
class Sums(unittest.TestCase):
    def test_count(self): self.assertEqual(primes(0, 1_000_000), 78498)
    def test_who(self): who()
