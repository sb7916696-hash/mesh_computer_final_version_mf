#ifndef MESH_GATE_H
#define MESH_GATE_H

/*
 * Shared ABI between the mesh-gate kernel driver (mesh-gate.sys) and the
 * Mesh-Compute user-mode service.
 *
 * Compiles cleanly in both WDK kernel mode (<ntddk.h>) and user mode
 * (<windows.h> + <winioctl.h>).
 */

#ifdef _KERNEL_MODE
#include <ntddk.h>
#else
#include <windows.h>
#include <winioctl.h>
#endif

#ifdef __cplusplus
extern "C" {
#endif

#define MESH_GATE_PROTOCOL_VERSION    1U

#define MESH_GATE_DEVICE_NAME_W       L"\\Device\\MeshGate"
#define MESH_GATE_SYMLINK_NAME_W      L"\\DosDevices\\MeshGate"
#define MESH_GATE_USER_PATH_W         L"\\\\.\\MeshGate"

#define MESH_GATE_MAX_IMAGE_PATH      260U
#define MESH_GATE_MAX_CMDLINE         1024U
#define MESH_GATE_DEFAULT_TIMEOUT_MS  100U
#define MESH_GATE_MAX_TIMEOUT_MS      150U
#define MESH_GATE_MAX_CACHE_BATCH     256U

/*
 * Inverted-call IOCTL: service submits an optional reply for a previous
 * request_id and waits for the next pending MESH_GATE_QUERY.
 */
#define MESH_GATE_IOCTL_QUERY_VERDICT \
    CTL_CODE(FILE_DEVICE_UNKNOWN, 0x801, METHOD_BUFFERED, FILE_ANY_ACCESS)

/*
 * Populates or updates the kernel fast-path verdict cache.
 */
#define MESH_GATE_IOCTL_SET_CACHE \
    CTL_CODE(FILE_DEVICE_UNKNOWN, 0x802, METHOD_BUFFERED, FILE_ANY_ACCESS)

/*
 * Toggles fail-open safe mode and configures the hard wait timeout (<= 150ms).
 */
#define MESH_GATE_IOCTL_SET_SAFE_MODE \
    CTL_CODE(FILE_DEVICE_UNKNOWN, 0x803, METHOD_BUFFERED, FILE_ANY_ACCESS)

typedef enum _MESH_GATE_VERDICT {
    MESH_GATE_VERDICT_ALLOW        = 0,
    MESH_GATE_VERDICT_ALLOW_FROZEN = 1,
    MESH_GATE_VERDICT_DENY         = 2
} MESH_GATE_VERDICT;

typedef enum _MESH_GATE_ELEVATION {
    MESH_GATE_ELEVATION_STANDARD = 0,
    MESH_GATE_ELEVATION_ELEVATED = 1,
    MESH_GATE_ELEVATION_SYSTEM   = 2
} MESH_GATE_ELEVATION;

#define MESH_GATE_CACHE_FLAG_CLEAR_EXISTING 0x00000001U

/*
 * Fast-path kernel verdict cache entry (32 bytes, naturally aligned).
 */
typedef struct _MESH_GATE_CACHE_ENTRY {
    UINT64 file_id;
    UINT64 file_size;
    INT64  last_write_time;
    UINT32 ttl_ms;
    UINT32 verdict; /* MESH_GATE_VERDICT */
} MESH_GATE_CACHE_ENTRY;

/*
 * Request payload for MESH_GATE_IOCTL_SET_CACHE.
 */
typedef struct _MESH_GATE_SET_CACHE_REQUEST {
    UINT32 version;
    UINT32 flags;
    UINT32 count;
    UINT32 reserved;
    MESH_GATE_CACHE_ENTRY entries[1];
} MESH_GATE_SET_CACHE_REQUEST;

/*
 * Request payload for MESH_GATE_IOCTL_SET_SAFE_MODE (16 bytes).
 */
typedef struct _MESH_GATE_SAFE_MODE_REQUEST {
    UINT32 version;
    UINT32 safe_mode_enabled; /* 0 = active gating, non-zero = fail-open bypass */
    UINT32 timeout_ms;        /* 0 = keep current, otherwise clamped <= 150 ms */
    UINT32 reserved;
} MESH_GATE_SAFE_MODE_REQUEST;

/*
 * Input payload for MESH_GATE_IOCTL_QUERY_VERDICT (32 bytes).
 */
typedef struct _MESH_GATE_VERDICT_REPLY {
    UINT32 version;
    UINT32 struct_size;
    UINT64 request_id;
    UINT32 verdict;         /* MESH_GATE_VERDICT */
    INT32  deny_status;     /* NTSTATUS when verdict == MESH_GATE_VERDICT_DENY */
    UINT32 reply_valid;     /* non-zero when answering request_id */
    UINT32 wait_timeout_ms; /* optional wait budget for next query (0 = default) */
} MESH_GATE_VERDICT_REPLY;

/*
 * Output payload for MESH_GATE_IOCTL_QUERY_VERDICT (2640 bytes, 8-byte aligned).
 */
typedef struct _MESH_GATE_QUERY {
    UINT32 version;
    UINT32 struct_size;
    UINT64 request_id;
    UINT32 pid;
    UINT32 ppid;
    UINT32 creator_pid;
    UINT32 session_id;
    UINT32 elevation;        /* MESH_GATE_ELEVATION */
    UINT32 reserved;
    UINT64 file_id;
    UINT64 file_size;
    INT64  last_write_time;
    UINT16 image_path_len;   /* WCHAR count excluding NUL */
    UINT16 command_line_len; /* WCHAR count excluding NUL */
    UINT32 flags;
    WCHAR  image_path[MESH_GATE_MAX_IMAGE_PATH];
    WCHAR  command_line[MESH_GATE_MAX_CMDLINE];
} MESH_GATE_QUERY;

#ifdef __cplusplus
}
#endif

#endif /* MESH_GATE_H */
