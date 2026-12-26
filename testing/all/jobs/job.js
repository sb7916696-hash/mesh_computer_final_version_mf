let count = 0; for (let n = 2; n < 12e6; n++) { let p = true; for (let d = 2; d * d <= n; d++) if (n % d === 0) { p = false; break } if (p) count++ }
console.log('primes', count); console.log('ran on', require('os').hostname())
