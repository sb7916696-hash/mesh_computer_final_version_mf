set c 0
for {set n 2} {$n < 400000} {incr n} { set p 1; for {set d 2} {$d * $d <= $n} {incr d} { if {$n % $d == 0} { set p 0; break } }; incr c $p }
puts "primes $c"; puts "ran on [info hostname]"
