my $c=0;for(my $n=2;$n<400000;$n++){my $p=1;for(my $d=2;$d*$d<=$n;$d++){if($n%$d==0){$p=0;last}}$c+=$p}print "primes $c\n";use Sys::Hostname;print "ran on ",hostname(),"\n";
