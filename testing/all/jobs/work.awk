BEGIN { for (n = 2; n < 400000; n++) { p = 1; for (d = 2; d * d <= n; d++) if (n % d == 0) { p = 0; break } c += p } print "primes " c; print "ran on " ENVIRON["COMPUTERNAME"] }
