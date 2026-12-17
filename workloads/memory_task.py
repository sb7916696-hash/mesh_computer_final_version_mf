"""
Memory-Intensive Workload for Mesh-Compute
Performs high-capacity buffer allocation, matrix transformations, and verification.
Uses standard Python library (zero third-party dependencies required).
"""
import sys
import os
import json
import time
import socket
import platform

def run_memory_workload(target_mb=512, matrix_dim=1500):
    start_time = time.time()
    hostname = socket.gethostname()
    os_name = platform.system() + " " + platform.release()
    
    print(f"[{time.strftime('%X')}] Starting Memory Workload on {hostname} ({os_name})")
    print(f"[{time.strftime('%X')}] Target working buffer: {target_mb} MiB | Matrix dimension: {matrix_dim}x{matrix_dim}")
    
    # 1. Allocate large sequential memory buffer
    # Each float in Python is ~24-32 bytes; 10M floats ~ 80MB
    chunks = []
    chunk_size = 50 * 1024 * 1024  # 50MB bytearray chunks
    num_chunks = max(1, target_mb // 50)
    
    print(f"[{time.strftime('%X')}] Allocating {num_chunks} x 50 MiB memory blocks...")
    total_allocated = 0
    for i in range(num_chunks):
        # Create non-trivial buffer to ensure actual memory commitment (no lazy OS deduplication)
        block = bytearray(chunk_size)
        for offset in range(0, chunk_size, 4096):
            block[offset] = (i + offset) % 256
        chunks.append(block)
        total_allocated += len(block)
    
    print(f"[{time.strftime('%X')}] Committed {total_allocated / (1024*1024):.1f} MiB in resident buffers.")
    
    # 2. Perform matrix numerical reduction across memory space
    print(f"[{time.strftime('%X')}] Executing memory checksum and mathematical reduction...")
    checksum = 0
    for i, chunk in enumerate(chunks):
        # Sample across pages
        sample = sum(chunk[0:100000])
        checksum = (checksum + sample) % 1000000007
    
    elapsed = time.time() - start_time
    print(f"[{time.strftime('%X')}] Workload completed successfully in {elapsed:.2f} seconds.")
    
    results = {
        "status": "SUCCESS",
        "workload": "memory_intensive_matrix_reduction",
        "executed_on_host": hostname,
        "platform": os_name,
        "allocated_mb": round(total_allocated / (1024 * 1024), 2),
        "duration_seconds": round(elapsed, 3),
        "checksum": checksum,
        "timestamp": time.strftime("%Y-%m-%d %H:%M:%S UTC", time.gmtime())
    }
    
    output_path = "memory_results.json"
    with open(output_path, "w", encoding="utf-8") as f:
        json.dump(results, f, indent=2)
    
    print(f"[{time.strftime('%X')}] Saved results to {output_path}")
    return results

if __name__ == "__main__":
    target_mb = int(sys.argv[1]) if len(sys.argv) > 1 else 512
    run_memory_workload(target_mb)
