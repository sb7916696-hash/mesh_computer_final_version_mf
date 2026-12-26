c=0; for ((n = 2; n < 60000; n++)); do p=1; for ((d = 2; d * d <= n; d++)); do ((n % d == 0)) && { p=0; break; }; done; ((c += p)); done
echo "primes $c"; echo "ran on $COMPUTERNAME"
