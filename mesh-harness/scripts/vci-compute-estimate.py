"""
Compute feasibility for the VCI BRAIN candidate sizes, from MEASURED speed on this PC.

Inputs measured on 2026-11-12 (Intel Core 5 210H, 8 cores / 12 threads, 15.7 GB RAM, no GPU,
CPU-only PyTorch 2.14):
  - fp32 matmul 1024x1024:          272.4 GFLOPS peak
  - 6.84M-param transformer, AdamW:  4,042 tokens/s  = 165.8 effective GFLOPS (6 * N * tokens/s)

Training cost uses the standard approximation FLOPs = 6 * N * D (dense decoder-only).
The configurations below are sketches for sizing only, not final architectures.

Usage: python scripts/vci-compute-estimate.py
"""
MEASURED_EFF_GFLOPS = 165.8
PEAK_GFLOPS = 272.4
RAM_GB = 15.7
SECONDS_PER_YEAR = 365.25 * 86400


def params(L, d, heads, kv_heads, ffn, vocab, tied=True):
    head_dim = d // heads
    attn = d * d + 2 * d * (kv_heads * head_dim) + d * d      # q, k+v (grouped-query), o
    mlp = 3 * d * ffn                                         # SwiGLU: gate, up, down
    norms = 2 * d
    emb = vocab * d
    total = L * (attn + mlp + norms) + emb + d + (0 if tied else vocab * d)
    return total


CANDIDATES = {
    "~350M": dict(L=28, d=1024, heads=16, kv_heads=4, ffn=2816, vocab=32768),
    "~600M": dict(L=32, d=1280, heads=20, kv_heads=4, ffn=3456, vocab=32768),
    "~900M": dict(L=36, d=1536, heads=24, kv_heads=6, ffn=4096, vocab=32768),
}


def fmt_time(seconds):
    if seconds < 3600 * 48:
        return "%.1f hours" % (seconds / 3600)
    if seconds < 86400 * 365 * 2:
        return "%.0f days" % (seconds / 86400)
    return "%.1f years" % (seconds / SECONDS_PER_YEAR)


print("Measured: %.1f effective GFLOPS training, %.1f GFLOPS peak fp32 matmul, %.1f GB RAM, no GPU\n" % (MEASURED_EFF_GFLOPS, PEAK_GFLOPS, RAM_GB))
print("%-7s %9s | %-12s %-9s %-14s %-14s | %-12s" % ("size", "params", "tokens", "FLOPs", "time @measured", "time @peak", "train RAM"))
for name, cfg in CANDIDATES.items():
    n = params(**cfg)
    ram = n * 16 / 1e9  # fp32 weights 4 + grads 4 + AdamW m,v 8 bytes/param; activations NOT included
    for label, tokens in (("20 tok/param", 20 * n), ("1B tokens", 1e9), ("200M tokens", 2e8)):
        flops = 6 * n * tokens
        print("%-7s %7.0fM | %-12s %-9s %-14s %-14s | %-12s" % (name, n / 1e6, label, "%.2e" % flops, fmt_time(flops / (MEASURED_EFF_GFLOPS * 1e9)), fmt_time(flops / (PEAK_GFLOPS * 1e9)), "%.1f GB+" % ram))
    print()

print("Smaller sketches this PC could train (same family, 1B tokens; names are the real parameter counts):")
for label, cfg in (("42M sketch", dict(L=12, d=512, heads=8, kv_heads=2, ffn=1408, vocab=16384)), ("81M sketch", dict(L=16, d=640, heads=10, kv_heads=2, ffn=1792, vocab=16384))):
    n = params(**cfg)
    flops = 6 * n * 1e9
    print("%-7s %7.1fM params  1B tokens: %.2e FLOPs = %s @measured; train RAM %.2f GB+" % (label, n / 1e6, flops, fmt_time(flops / (MEASURED_EFF_GFLOPS * 1e9)), n * 16 / 1e9))

print("\nInference KV cache per token (fp16), 600M sketch: %d bytes" % (2 * 32 * 4 * (1280 // 20) * 2))
