"""
Chunk Task Worker for Distributed Workload Splitting
Processes a dedicated slice/partition of a larger dataset and writes chunk_<id>_result.json.
"""
import sys
import os
import json
import time
import socket
import hashlib

def run_chunk(chunk_id, total_chunks, items_per_chunk=1000):
    start = time.time()
    hostname = socket.gethostname()
    
    print(f"[{time.strftime('%X')}] Processing Chunk {chunk_id}/{total_chunks} on {hostname}")
    print(f"[{time.strftime('%X')}] Handling {items_per_chunk:,} data records...")
    
    records_processed = 0
    accumulator = 0
    
    for i in range(items_per_chunk):
        item_key = f"record-{chunk_id}-{i}".encode('utf-8')
        digest = hashlib.md5(item_key).hexdigest()
        accumulator = (accumulator + int(digest[:6], 16)) % 1000000007
        records_processed += 1
        
    elapsed = time.time() - start
    output_filename = f"chunk_{chunk_id}_result.json"
    
    result = {
        "status": "SUCCESS",
        "chunk_id": chunk_id,
        "total_chunks": total_chunks,
        "records_processed": records_processed,
        "checksum": accumulator,
        "executed_on_host": hostname,
        "duration_seconds": round(elapsed, 3),
        "timestamp": time.strftime("%Y-%m-%d %H:%M:%S UTC", time.gmtime())
    }
    
    with open(output_filename, "w", encoding="utf-8") as f:
        json.dump(result, f, indent=2)
        
    print(f"[{time.strftime('%X')}] Chunk {chunk_id} finished in {elapsed:.3f}s. Saved {output_filename}")
    return result

if __name__ == "__main__":
    chunk_id = int(sys.argv[1]) if len(sys.argv) > 1 else 1
    total_chunks = int(sys.argv[2]) if len(sys.argv) > 2 else 10
    items = int(sys.argv[3]) if len(sys.argv) > 3 else 1000
    run_chunk(chunk_id, total_chunks, items)
