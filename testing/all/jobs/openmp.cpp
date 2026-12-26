#include <cstdio>
#include <cstdlib>
int main() { long c = 0;
#pragma omp parallel for reduction(+:c) schedule(dynamic, 1000)
  for (int n = 2; n < 40000000; n++) { bool ok = true; for (int d = 2; (long long)d * d <= n; d++) if (n % d == 0) { ok = false; break; } c += ok; }
  printf("primes %ld\nran on %s\n", c, getenv("COMPUTERNAME")); }
