/** About 30 seconds of work that says which laptop did it. */
public class Job {
    public static void main(String[] args) throws Exception {
        long end = System.currentTimeMillis() + 30000;
        long total = 0;
        while (System.currentTimeMillis() < end) {
            for (long i = 0; i < 100000; i++) total += i * i;
        }
        System.out.println("This job ran on: " + java.net.InetAddress.getLocalHost().getHostName());
    }
}
