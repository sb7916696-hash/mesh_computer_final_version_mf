program work
  integer :: n, d, c; logical :: ok; character(len=64) :: host
  c = 0
  do n = 2, 12000000
    ok = .true.; d = 2
    do while (d * d <= n)
      if (mod(n, d) == 0) then
        ok = .false.; exit
      end if
      d = d + 1
    end do
    if (ok) c = c + 1
  end do
  call get_environment_variable("COMPUTERNAME", host)
  print '(A,I0)', "primes ", c
  print '(A,A)', "ran on ", trim(host)
end program
