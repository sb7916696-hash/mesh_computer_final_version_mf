//! A program Mesh has never heard of: about 30 seconds of work, then the name of
//! the laptop that did it. Build with: rustc -O crunch.rs
use std::io::Write;
use std::time::{Duration, Instant};

fn main() {
    let start = Instant::now();
    let mut total = 0u64;
    while start.elapsed() < Duration::from_secs(30) {
        for i in 0..100_000u64 {
            total = total.wrapping_add(std::hint::black_box(i * i));
        }
    }
    std::hint::black_box(total);
    print!("This job ran on: ");
    let _ = std::io::stdout().flush();
    // The computer's own answer; the COMPUTERNAME variable travels with the job.
    let _ = std::process::Command::new("hostname").status();
}
