#include <stdio.h>
#include <windows.h>
static volatile LONG count; static DWORD WINAPI part(void *p) { long k = (long)(size_t)p; for (int n = k; n < 40000000; n += 8) { int ok = n > 1; for (int d = 2; (long long)d * d <= n; d++) if (n % d == 0) { ok = 0; break; } if (ok) InterlockedIncrement(&count); } return 0; }
int main(void) { HANDLE t[8]; for (int i = 0; i < 8; i++) t[i] = CreateThread(0, 0, part, (void *)(size_t)i, 0, 0); WaitForMultipleObjects(8, t, 1, INFINITE);
  char name[256]; DWORD size = 256; GetComputerNameA(name, &size); printf("primes %ld\nran on %s\n", count, name); return 0; }
