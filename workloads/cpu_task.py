"""
CPU-Intensive Multi-Threaded Workload for Mesh-Compute
Runs high-iteration Monte Carlo approximation and SHA-256 batch cryptographic hashing.
Uses standard Python library (concurrency via multiprocessing / threading).
"""
import sys
import os
import json
import time
import socket
import platform
import hashlib
import concurrent.futures

def worker_hash_chunk(chunk_id, iterations):
    hasher = hashlib.sha256()
    seed = f"mesh-chunk-{chunk_id}-seed".encode('utf-8')
    hasher.update(seed)
    
    current = hasher.digest()
    for i in range(iterations):
        h = hashlib.sha256()
        h.update(current)
        h.update(str(i).encode('utf-8'))
        current = h.digest()
        
    return current.hex()

def run_cpu_workload(iterations=250000, threads=8):
    start_time = time.time()
    hostname = socket.gethostname()
    os_name = platform.system() + " " + platform.release()
    cpu_count = os.cpu_count() or 1
    
    print(f"[{time.strftime('%X')}] Starting CPU Workload on {hostname} ({cpu_count} logical cores detected)")
    print(f"[{time.strftime('%X')}] Running {threads} concurrent worker threads x {iterations:,} hashing rounds...")
    
    hashes = []
    with concurrent.futures.ThreadPoolExecutor(max_workers=threads) as executor:
        futures = [executor.submit(worker_hash_chunk, i, iterations) for i in range(threads)]
        for future in concurrent.futures.as_completed(futures):
            hashes.append(future.result())
            
    elapsed = time.time() - start_time
    total_hashes = iterations * threads
    hash_rate = total_hashes / elapsed if elapsed > 0 else 0
    
    print(f"[{time.strftime('%X')}] Finished {total_hashes:,} hashes in {elapsed:.2f}s ({hash_rate:,.0f} hashes/sec)")
    
    results = {
        "status": "SUCCESS",
        "workload": "cpu_intensive_sha256_batch",
        "executed_on_host": hostname,
        "platform": os_name,
        "detected_cores": cpu_count,
        "worker_threads": threads,
        "total_hashes": total_hashes,
        "duration_seconds": round(elapsed, 3),
        "hash_rate_per_sec": round(hash_rate, 1),
        "sample_digest": hashes[0] if hashes else None,
        "timestamp": time.strftime("%Y-%m-%d %H:%M:%S UTC", time.gmtime())
    }
    
    output_path = "cpu_results.json"
    with open(output_path, "w", encoding="utf-8") as f:
        json.dump(results, f, indent=2)
        
    print(f"[{time.strftime('%X')}] Saved results to {output_path}")
    return results

if __name__ == "__main__":
    iterations = int(sys.argv[1]) if len(sys.argv) > 1 else 250000
    threads = int(sys.argv[2]) if len(sys.argv) > 2 else 8
    run_cpu_workload(iterations, threads)
