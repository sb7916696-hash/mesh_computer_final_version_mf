let prime n = n > 1 && Seq.forall (fun d -> n % d <> 0) (seq { 2 .. int (sqrt (float n)) })
printfn "primes %d" (Seq.length (Seq.filter prime (seq { 0 .. 299999 })))
printfn "ran on %s" System.Environment.MachineName
