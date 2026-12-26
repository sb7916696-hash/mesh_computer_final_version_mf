import multiprocessing
from common import primes, who
def piece(n): return primes(n, n + 100_000)
if __name__ == "__main__":
    with multiprocessing.Pool(8) as pool: print("primes", sum(pool.map(piece, range(0, 4_000_000, 100_000))))
    who()
