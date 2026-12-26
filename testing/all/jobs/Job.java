public class Job { public static void main(String[] a) throws Exception {
  long c = java.util.stream.IntStream.range(2, 20_000_000).parallel().filter(n -> { for (int d = 2; d * d <= n; d++) if (n % d == 0) return false; return true; }).count();
  System.out.println("primes " + c); System.out.println("ran on " + java.net.InetAddress.getLocalHost().getHostName()); } }
