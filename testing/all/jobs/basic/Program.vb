Module Program
  Sub Main()
    Dim c = 0
    For n = 2 To 11999999
      Dim ok = True, d = 2
      While CLng(d) * d <= n
        If n Mod d = 0 Then
          ok = False
          Exit While
        End If
        d += 1
      End While
      If ok Then c += 1
    Next
    System.Console.WriteLine("primes " & c)
    System.Console.WriteLine("ran on " & System.Environment.MachineName)
  End Sub
End Module
