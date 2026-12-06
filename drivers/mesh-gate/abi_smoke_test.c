#include <stddef.h>
#include <stdio.h>
#include "mesh-gate.h"

static int check_eq(const char *expr, size_t actual, size_t expected) {
    if (actual != expected) {
        fprintf(stderr, "FAIL: %s (%zu) != %zu\n", expr, actual, expected);
        return 0;
    }
    return 1;
}

int main(void) {
    int ok = 1;
    ok &= check_eq("MESH_GATE_PROTOCOL_VERSION", MESH_GATE_PROTOCOL_VERSION, 1);
    ok &= check_eq("MESH_GATE_VERDICT_ALLOW", MESH_GATE_VERDICT_ALLOW, 0);
    ok &= check_eq("MESH_GATE_VERDICT_ALLOW_FROZEN", MESH_GATE_VERDICT_ALLOW_FROZEN, 1);
    ok &= check_eq("MESH_GATE_VERDICT_DENY", MESH_GATE_VERDICT_DENY, 2);

    ok &= check_eq("sizeof(MESH_GATE_CACHE_ENTRY)", sizeof(MESH_GATE_CACHE_ENTRY), 32);
    ok &= check_eq("offsetof(CACHE_ENTRY.file_id)", offsetof(MESH_GATE_CACHE_ENTRY, file_id), 0);
    ok &= check_eq("offsetof(CACHE_ENTRY.file_size)", offsetof(MESH_GATE_CACHE_ENTRY, file_size), 8);
    ok &= check_eq("offsetof(CACHE_ENTRY.last_write_time)", offsetof(MESH_GATE_CACHE_ENTRY, last_write_time), 16);
    ok &= check_eq("offsetof(CACHE_ENTRY.ttl_ms)", offsetof(MESH_GATE_CACHE_ENTRY, ttl_ms), 24);
    ok &= check_eq("offsetof(CACHE_ENTRY.verdict)", offsetof(MESH_GATE_CACHE_ENTRY, verdict), 28);

    ok &= check_eq("sizeof(MESH_GATE_SAFE_MODE_REQUEST)", sizeof(MESH_GATE_SAFE_MODE_REQUEST), 16);
    ok &= check_eq("sizeof(MESH_GATE_VERDICT_REPLY)", sizeof(MESH_GATE_VERDICT_REPLY), 32);
    ok &= check_eq("sizeof(MESH_GATE_QUERY)", sizeof(MESH_GATE_QUERY), 2640);
    ok &= check_eq("offsetof(QUERY.image_path)", offsetof(MESH_GATE_QUERY, image_path), 72);
    ok &= check_eq("offsetof(QUERY.command_line)", offsetof(MESH_GATE_QUERY, command_line), 72 + 520);

    ok &= check_eq("IOCTL_QUERY != IOCTL_CACHE",
                   (size_t)(MESH_GATE_IOCTL_QUERY_VERDICT != MESH_GATE_IOCTL_SET_CACHE), 1);
    ok &= check_eq("IOCTL_CACHE != IOCTL_SAFE_MODE",
                   (size_t)(MESH_GATE_IOCTL_SET_CACHE != MESH_GATE_IOCTL_SET_SAFE_MODE), 1);
    ok &= check_eq("IOCTL_QUERY != IOCTL_SAFE_MODE",
                   (size_t)(MESH_GATE_IOCTL_QUERY_VERDICT != MESH_GATE_IOCTL_SET_SAFE_MODE), 1);

    if (!ok) {
        return 1;
    }

    printf("mesh-gate ABI smoke test PASSED (QUERY=%zu, CACHE_ENTRY=%zu, REPLY=%zu)\n",
           sizeof(MESH_GATE_QUERY),
           sizeof(MESH_GATE_CACHE_ENTRY),
           sizeof(MESH_GATE_VERDICT_REPLY));
    return 0;
}
