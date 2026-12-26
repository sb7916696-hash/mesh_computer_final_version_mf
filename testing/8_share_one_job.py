"""One job, split across the laptops: counts primes, and says who did what."""
import collections
import socket
import time
from concurrent.futures import ProcessPoolExecutor


def primes(start):
    found = 0
    for n in range(start, start + 20_000):
        if n > 1 and all(n % d for d in range(2, int(n**0.5) + 1)):
            found += 1
    return socket.gethostname(), found


if __name__ == "__main__":
    begin = time.perf_counter()
    with ProcessPoolExecutor() as pool:
        answers = list(pool.map(primes, range(0, 12_000_000, 20_000)))
    print("Primes below 12 million:", sum(n for _, n in answers))
    for laptop, pieces in collections.Counter(name for name, _ in answers).items():
        print(f"  {laptop} did {pieces} of {len(answers)} pieces")
    print(f"Time: {time.perf_counter() - begin:.0f} s")
