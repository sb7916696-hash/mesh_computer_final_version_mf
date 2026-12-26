$end=(Get-Date).AddSeconds(10);$n=0;while((Get-Date) -lt $end){$n++}
"counted $($n -gt 0)"
"ran on $env:COMPUTERNAME"
