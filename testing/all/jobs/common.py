"""Shared by the Python jobs: some work with a known answer, and who did it."""
import socket
import time


def primes(start, stop):
    return sum(1 for n in range(start, stop) if n > 1 and all(n % d for d in range(2, int(n**0.5) + 1)))


def who():
    print("ran on", socket.gethostname(), flush=True)


def spend(seconds):
    end = time.time() + seconds
    while time.time() < end:
        sum(i * i for i in range(10000))
