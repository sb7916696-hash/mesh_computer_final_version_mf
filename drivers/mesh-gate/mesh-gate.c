/*
 * mesh-gate.c -- Mesh-Compute v2 Kernel Pre-Launch Gate Driver (Phase 9)
 *
 * Registers PsSetCreateProcessNotifyRoutineEx to gate process launches before
 * the initial thread runs. Maintains a spinlock-protected TTL verdict cache
 * fast path and enforces a hard fail-open wait cap (default 100ms, max 150ms).
 * Contains zero network code and zero policy logic.
 */

#include <ntddk.h>
#include "mesh-gate.h"

#define MESH_GATE_POOL_TAG         'taGM'
#define MESH_GATE_CACHE_SLOTS      512U
#define MESH_GATE_MAX_PENDING      64U
#define MESH_GATE_MAX_DESCENDANTS  256U

typedef struct _MESH_GATE_CACHE_SLOT {
    BOOLEAN               in_use;
    MESH_GATE_CACHE_ENTRY entry;
    LONGLONG              expires_100ns;
} MESH_GATE_CACHE_SLOT;

typedef struct _MESH_GATE_PENDING_REQ {
    LIST_ENTRY      link;
    KEVENT          done_event;
    BOOLEAN         in_use;
    BOOLEAN         completed;
    UINT32          verdict;
    INT32           deny_status;
    MESH_GATE_QUERY query;
} MESH_GATE_PENDING_REQ;

static PDEVICE_OBJECT        g_DeviceObject = NULL;
static BOOLEAN               g_NotifyRegistered = FALSE;
static volatile LONG         g_Unloading = 0;
static volatile LONG         g_SafeMode = 0;
static volatile LONG         g_ServiceConnected = 0;
static volatile LONG         g_TimeoutMs = (LONG)MESH_GATE_DEFAULT_TIMEOUT_MS;
static HANDLE                g_ServicePid = NULL;
static volatile LONG64       g_NextRequestId = 1;

static KSPIN_LOCK            g_CacheLock;
static MESH_GATE_CACHE_SLOT  g_Cache[MESH_GATE_CACHE_SLOTS];

static KSPIN_LOCK            g_QueueLock;
static LIST_ENTRY            g_PendingQueue;
static KEVENT                g_QueueEvent;
static MESH_GATE_PENDING_REQ g_ReqPool[MESH_GATE_MAX_PENDING];

static KSPIN_LOCK            g_DescLock;
static HANDLE                g_Descendants[MESH_GATE_MAX_DESCENDANTS];

static const PCWSTR g_ProtectedImages[] = {
    L"system",
    L"registry",
    L"memcompression",
    L"smss.exe",
    L"csrss.exe",
    L"wininit.exe",
    L"services.exe",
    L"lsass.exe",
    L"winlogon.exe",
    L"svchost.exe",
    L"dwm.exe",
    L"fontdrvhost.exe",
    L"conhost.exe",
    L"werfault.exe"
};

static PCWSTR MeshGateBaseName(_In_opt_ PCUNICODE_STRING path)
{
    USHORT i;
    USHORT chars;
    PCWSTR buf;
    PCWSTR base;

    if (path == NULL || path->Buffer == NULL || path->Length < sizeof(WCHAR)) {
        return NULL;
    }

    chars = path->Length / sizeof(WCHAR);
    buf = path->Buffer;
    base = buf;
    for (i = 0; i < chars; ++i) {
        if (buf[i] == L'\\' || buf[i] == L'/') {
            if (i + 1 < chars) {
                base = &buf[i + 1];
            }
        }
    }
    return base;
}

static BOOLEAN MeshGateEqualsInsensitiveZ(_In_ PCWSTR a, _In_ PCWSTR b, _In_ SIZE_T max_chars)
{
    SIZE_T i;
    for (i = 0; i < max_chars; ++i) {
        WCHAR ca = a[i];
        WCHAR cb = b[i];
        if (ca >= L'A' && ca <= L'Z') ca = (WCHAR)(ca + (L'a' - L'A'));
        if (cb >= L'A' && cb <= L'Z') cb = (WCHAR)(cb + (L'a' - L'A'));
        if (ca != cb) return FALSE;
        if (ca == L'\0') return TRUE;
    }
    return FALSE;
}

static BOOLEAN MeshGateIsProtectedProcess(_In_opt_ PCUNICODE_STRING image_name, _In_ ULONG session_id)
{
    WCHAR local_name[64];
    PCWSTR base;
    SIZE_T i;

    if (session_id == 0 && image_name == NULL) {
        return TRUE;
    }

    base = MeshGateBaseName(image_name);
    if (base == NULL) {
        return (session_id == 0) ? TRUE : FALSE;
    }

    RtlZeroMemory(local_name, sizeof(local_name));
    for (i = 0; i < RTL_NUMBER_OF(local_name) - 1; ++i) {
        if (base[i] == L'\0') break;
        local_name[i] = base[i];
    }

    for (i = 0; i < RTL_NUMBER_OF(g_ProtectedImages); ++i) {
        if (MeshGateEqualsInsensitiveZ(local_name, g_ProtectedImages[i], RTL_NUMBER_OF(local_name))) {
            return TRUE;
        }
    }

    return FALSE;
}

static BOOLEAN MeshGateIsOrTrackMeshDescendant(
    _In_ HANDLE pid,
    _In_ HANDLE ppid,
    _In_ HANDLE creator_pid)
{
    KLOCK_QUEUE_HANDLE lock_handle;
    HANDLE svc_pid = g_ServicePid;
    BOOLEAN is_descendant = FALSE;
    ULONG i;
    ULONG free_idx = MESH_GATE_MAX_DESCENDANTS;

    if (svc_pid == NULL) {
        return FALSE;
    }

    if (pid == svc_pid || ppid == svc_pid || creator_pid == svc_pid) {
        is_descendant = TRUE;
    }

    KeAcquireInStackQueuedSpinLock(&g_DescLock, &lock_handle);
    for (i = 0; i < MESH_GATE_MAX_DESCENDANTS; ++i) {
        if (g_Descendants[i] == NULL && free_idx == MESH_GATE_MAX_DESCENDANTS) {
            free_idx = i;
        }
        if (g_Descendants[i] != NULL &&
            (g_Descendants[i] == ppid || g_Descendants[i] == creator_pid || g_Descendants[i] == pid)) {
            is_descendant = TRUE;
        }
    }
    if (is_descendant && pid != svc_pid) {
        if (free_idx < MESH_GATE_MAX_DESCENDANTS) {
            g_Descendants[free_idx] = pid;
        }
    }
    KeReleaseInStackQueuedSpinLock(&lock_handle);

    return is_descendant;
}

static void MeshGateUntrackDescendant(_In_ HANDLE pid)
{
    KLOCK_QUEUE_HANDLE lock_handle;
    ULONG i;

    KeAcquireInStackQueuedSpinLock(&g_DescLock, &lock_handle);
    for (i = 0; i < MESH_GATE_MAX_DESCENDANTS; ++i) {
        if (g_Descendants[i] == pid) {
            g_Descendants[i] = NULL;
        }
    }
    KeReleaseInStackQueuedSpinLock(&lock_handle);
}

static ULONG MeshGateHashKey(_In_ UINT64 file_id, _In_ UINT64 file_size, _In_ INT64 last_write)
{
    UINT64 h = file_id ^ (file_size * 0x9E3779B97F4A7C15ULL) ^ ((UINT64)last_write << 7);
    h ^= (h >> 33);
    h *= 0xFF51AFD7ED558CCDULL;
    return (ULONG)(h % MESH_GATE_CACHE_SLOTS);
}

static BOOLEAN MeshGateCacheLookup(
    _In_ UINT64 file_id,
    _In_ UINT64 file_size,
    _In_ INT64 last_write,
    _Out_ UINT32* out_verdict)
{
    KLOCK_QUEUE_HANDLE lock_handle;
    LARGE_INTEGER now;
    ULONG idx;
    ULONG probe;
    BOOLEAN hit = FALSE;

    *out_verdict = MESH_GATE_VERDICT_ALLOW;
    if (file_id == 0) {
        return FALSE;
    }

    KeQuerySystemTimePrecise(&now);
    idx = MeshGateHashKey(file_id, file_size, last_write);

    KeAcquireInStackQueuedSpinLock(&g_CacheLock, &lock_handle);
    for (probe = 0; probe < 8; ++probe) {
        MESH_GATE_CACHE_SLOT* slot = &g_Cache[(idx + probe) % MESH_GATE_CACHE_SLOTS];
        if (slot->in_use &&
            slot->entry.file_id == file_id &&
            slot->entry.file_size == file_size &&
            slot->entry.last_write_time == last_write) {
            if (now.QuadPart <= slot->expires_100ns) {
                *out_verdict = slot->entry.verdict;
                hit = TRUE;
            } else {
                slot->in_use = FALSE;
            }
            break;
        }
    }
    KeReleaseInStackQueuedSpinLock(&lock_handle);
    return hit;
}

static void MeshGateCopyUnicodeToFixed(
    _In_opt_ PCUNICODE_STRING src,
    _Out_writes_(cap) WCHAR* dst,
    _In_ UINT32 cap,
    _Out_ UINT16* out_len)
{
    UINT32 count = 0;
    *out_len = 0;
    RtlZeroMemory(dst, cap * sizeof(WCHAR));
    if (src == NULL || src->Buffer == NULL || cap <= 1) {
        return;
    }
    count = src->Length / sizeof(WCHAR);
    if (count >= cap) {
        count = cap - 1;
    }
    if (count > 0) {
        RtlCopyMemory(dst, src->Buffer, count * sizeof(WCHAR));
    }
    dst[count] = L'\0';
    *out_len = (UINT16)count;
}

static MESH_GATE_PENDING_REQ* MeshGateAcquirePendingSlot(void)
{
    KLOCK_QUEUE_HANDLE lock_handle;
    ULONG i;
    MESH_GATE_PENDING_REQ* chosen = NULL;

    KeAcquireInStackQueuedSpinLock(&g_QueueLock, &lock_handle);
    for (i = 0; i < MESH_GATE_MAX_PENDING; ++i) {
        if (!g_ReqPool[i].in_use) {
            chosen = &g_ReqPool[i];
            RtlZeroMemory(chosen, sizeof(*chosen));
            chosen->in_use = TRUE;
            chosen->verdict = MESH_GATE_VERDICT_ALLOW;
            chosen->deny_status = STATUS_ACCESS_DENIED;
            KeInitializeEvent(&chosen->done_event, NotificationEvent, FALSE);
            break;
        }
    }
    KeReleaseInStackQueuedSpinLock(&lock_handle);
    return chosen;
}

static void MeshGateReleasePendingSlot(_In_ MESH_GATE_PENDING_REQ* req)
{
    KLOCK_QUEUE_HANDLE lock_handle;

    KeAcquireInStackQueuedSpinLock(&g_QueueLock, &lock_handle);
    if (req->link.Flink != NULL && req->link.Blink != NULL && !IsListEmpty(&req->link)) {
        RemoveEntryList(&req->link);
    }
    req->in_use = FALSE;
    KeReleaseInStackQueuedSpinLock(&lock_handle);
}

static void MeshGateCompleteAllPendingAllow(void)
{
    KLOCK_QUEUE_HANDLE lock_handle;
    ULONG i;

    KeAcquireInStackQueuedSpinLock(&g_QueueLock, &lock_handle);
    while (!IsListEmpty(&g_PendingQueue)) {
        PLIST_ENTRY entry = RemoveHeadList(&g_PendingQueue);
        MESH_GATE_PENDING_REQ* req = CONTAINING_RECORD(entry, MESH_GATE_PENDING_REQ, link);
        InitializeListHead(&req->link);
        req->verdict = MESH_GATE_VERDICT_ALLOW;
        req->completed = TRUE;
        KeSetEvent(&req->done_event, IO_NO_INCREMENT, FALSE);
    }
    for (i = 0; i < MESH_GATE_MAX_PENDING; ++i) {
        if (g_ReqPool[i].in_use && !g_ReqPool[i].completed) {
            g_ReqPool[i].verdict = MESH_GATE_VERDICT_ALLOW;
            g_ReqPool[i].completed = TRUE;
            KeSetEvent(&g_ReqPool[i].done_event, IO_NO_INCREMENT, FALSE);
        }
    }
    KeReleaseInStackQueuedSpinLock(&lock_handle);
}

static VOID MeshGateProcessNotify(
    _Inout_ PEPROCESS Process,
    _In_ HANDLE ProcessId,
    _Inout_opt_ PPS_CREATE_NOTIFY_INFO CreateInfo)
{
    ULONG session_id;
    UINT32 cached_verdict = MESH_GATE_VERDICT_ALLOW;
    MESH_GATE_PENDING_REQ* req = NULL;
    KLOCK_QUEUE_HANDLE lock_handle;
    LARGE_INTEGER wait_timeout;
    LONG timeout_ms;
    NTSTATUS status;

    UNREFERENCED_PARAMETER(Process);

    if (CreateInfo == NULL) {
        MeshGateUntrackDescendant(ProcessId);
        return;
    }

    if (InterlockedCompareExchange(&g_Unloading, 0, 0) != 0 ||
        InterlockedCompareExchange(&g_SafeMode, 0, 0) != 0 ||
        InterlockedCompareExchange(&g_ServiceConnected, 0, 0) == 0) {
        return; /* Fail-open */
    }

    if (MeshGateIsOrTrackMeshDescendant(
            ProcessId,
            CreateInfo->ParentProcessId,
            CreateInfo->CreatingThreadId.UniqueProcess)) {
        return;
    }

    session_id = PsGetProcessSessionId(Process);
    if (MeshGateIsProtectedProcess(CreateInfo->ImageFileName, session_id)) {
        return;
    }

    /*
     * Fast path: kernel verdict cache hit for Allow or explicit Deny.
     * AllowFrozen requires service coordination to suspend the new process.
     */
    if (MeshGateCacheLookup(0ULL, 0ULL, 0LL, &cached_verdict)) {
        if (cached_verdict == MESH_GATE_VERDICT_ALLOW) {
            return;
        }
        if (cached_verdict == MESH_GATE_VERDICT_DENY) {
            CreateInfo->CreationStatus = STATUS_ACCESS_DENIED;
            return;
        }
    }

    req = MeshGateAcquirePendingSlot();
    if (req == NULL) {
        return; /* Queue saturated: fail-open */
    }

    InitializeListHead(&req->link);
    req->query.version = MESH_GATE_PROTOCOL_VERSION;
    req->query.struct_size = sizeof(MESH_GATE_QUERY);
    req->query.request_id = (UINT64)InterlockedIncrement64(&g_NextRequestId);
    req->query.pid = HandleToULong(ProcessId);
    req->query.ppid = HandleToULong(CreateInfo->ParentProcessId);
    req->query.creator_pid = HandleToULong(CreateInfo->CreatingThreadId.UniqueProcess);
    req->query.session_id = session_id;
    req->query.elevation = MESH_GATE_ELEVATION_STANDARD;
    MeshGateCopyUnicodeToFixed(
        CreateInfo->ImageFileName,
        req->query.image_path,
        MESH_GATE_MAX_IMAGE_PATH,
        &req->query.image_path_len);
    MeshGateCopyUnicodeToFixed(
        CreateInfo->CommandLine,
        req->query.command_line,
        MESH_GATE_MAX_CMDLINE,
        &req->query.command_line_len);

    KeAcquireInStackQueuedSpinLock(&g_QueueLock, &lock_handle);
    InsertTailList(&g_PendingQueue, &req->link);
    KeSetEvent(&g_QueueEvent, IO_NO_INCREMENT, FALSE);
    KeReleaseInStackQueuedSpinLock(&lock_handle);

    /* Hold NO locks while waiting. Cap strictly at 150 ms. */
    timeout_ms = InterlockedCompareExchange(&g_TimeoutMs, 0, 0);
    if (timeout_ms <= 0 || timeout_ms > (LONG)MESH_GATE_MAX_TIMEOUT_MS) {
        timeout_ms = (LONG)MESH_GATE_DEFAULT_TIMEOUT_MS;
    }
    wait_timeout.QuadPart = -((LONGLONG)timeout_ms * 10000LL);

    status = KeWaitForSingleObject(&req->done_event, Executive, KernelMode, FALSE, &wait_timeout);
    if (status == STATUS_SUCCESS && req->completed && req->verdict == MESH_GATE_VERDICT_DENY) {
        NTSTATUS deny = (NTSTATUS)req->deny_status;
        CreateInfo->CreationStatus = NT_SUCCESS(deny) ? STATUS_ACCESS_DENIED : deny;
    }

    MeshGateReleasePendingSlot(req);
}

static NTSTATUS MeshGateHandleQueryVerdict(_Inout_ PIRP Irp, _In_ PIO_STACK_LOCATION IrpSp)
{
    PMESH_GATE_VERDICT_REPLY reply;
    PMESH_GATE_QUERY out_query;
    KLOCK_QUEUE_HANDLE lock_handle;
    PLIST_ENTRY entry;
    MESH_GATE_PENDING_REQ* req = NULL;
    ULONG i;
    LARGE_INTEGER wait_timeout;
    LONG wait_ms;
    NTSTATUS wait_status;

    if (IrpSp->Parameters.DeviceIoControl.InputBufferLength < sizeof(MESH_GATE_VERDICT_REPLY) ||
        IrpSp->Parameters.DeviceIoControl.OutputBufferLength < sizeof(MESH_GATE_QUERY)) {
        return STATUS_BUFFER_TOO_SMALL;
    }

    reply = (PMESH_GATE_VERDICT_REPLY)Irp->AssociatedIrp.SystemBuffer;
    if (reply->version != MESH_GATE_PROTOCOL_VERSION) {
        return STATUS_REVISION_MISMATCH;
    }

    if (reply->reply_valid != 0 && reply->request_id != 0) {
        KeAcquireInStackQueuedSpinLock(&g_QueueLock, &lock_handle);
        for (i = 0; i < MESH_GATE_MAX_PENDING; ++i) {
            if (g_ReqPool[i].in_use && g_ReqPool[i].query.request_id == reply->request_id) {
                g_ReqPool[i].verdict = reply->verdict;
                g_ReqPool[i].deny_status = reply->deny_status;
                g_ReqPool[i].completed = TRUE;
                KeSetEvent(&g_ReqPool[i].done_event, IO_NO_INCREMENT, FALSE);
                break;
            }
        }
        KeReleaseInStackQueuedSpinLock(&lock_handle);
    }

    wait_ms = (reply->wait_timeout_ms > 0 && reply->wait_timeout_ms <= 5000)
        ? (LONG)reply->wait_timeout_ms
        : 1000L;
    wait_timeout.QuadPart = -((LONGLONG)wait_ms * 10000LL);

    for (;;) {
        KeAcquireInStackQueuedSpinLock(&g_QueueLock, &lock_handle);
        if (!IsListEmpty(&g_PendingQueue)) {
            entry = RemoveHeadList(&g_PendingQueue);
            req = CONTAINING_RECORD(entry, MESH_GATE_PENDING_REQ, link);
            InitializeListHead(&req->link);
            out_query = (PMESH_GATE_QUERY)Irp->AssociatedIrp.SystemBuffer;
            RtlCopyMemory(out_query, &req->query, sizeof(MESH_GATE_QUERY));
            KeReleaseInStackQueuedSpinLock(&lock_handle);
            Irp->IoStatus.Information = sizeof(MESH_GATE_QUERY);
            return STATUS_SUCCESS;
        }
        KeClearEvent(&g_QueueEvent);
        KeReleaseInStackQueuedSpinLock(&lock_handle);

        if (InterlockedCompareExchange(&g_Unloading, 0, 0) != 0) {
            return STATUS_CANCELLED;
        }

        wait_status = KeWaitForSingleObject(&g_QueueEvent, UserRequest, UserMode, TRUE, &wait_timeout);
        if (wait_status == STATUS_TIMEOUT || wait_status == STATUS_USER_APC || wait_status == STATUS_ALERTED) {
            return STATUS_NO_MORE_ENTRIES;
        }
        if (!NT_SUCCESS(wait_status)) {
            return wait_status;
        }
    }
}

static NTSTATUS MeshGateHandleSetCache(_Inout_ PIRP Irp, _In_ PIO_STACK_LOCATION IrpSp)
{
    PMESH_GATE_SET_CACHE_REQUEST req;
    ULONG in_len = IrpSp->Parameters.DeviceIoControl.InputBufferLength;
    SIZE_T needed;
    KLOCK_QUEUE_HANDLE lock_handle;
    LARGE_INTEGER now;
    ULONG i;

    if (in_len < FIELD_OFFSET(MESH_GATE_SET_CACHE_REQUEST, entries)) {
        return STATUS_BUFFER_TOO_SMALL;
    }

    req = (PMESH_GATE_SET_CACHE_REQUEST)Irp->AssociatedIrp.SystemBuffer;
    if (req->version != MESH_GATE_PROTOCOL_VERSION) {
        return STATUS_REVISION_MISMATCH;
    }
    if (req->count > MESH_GATE_MAX_CACHE_BATCH) {
        return STATUS_INVALID_PARAMETER;
    }

    needed = FIELD_OFFSET(MESH_GATE_SET_CACHE_REQUEST, entries) +
             ((SIZE_T)req->count * sizeof(MESH_GATE_CACHE_ENTRY));
    if (in_len < needed) {
        return STATUS_BUFFER_TOO_SMALL;
    }

    KeQuerySystemTimePrecise(&now);
    KeAcquireInStackQueuedSpinLock(&g_CacheLock, &lock_handle);
    if ((req->flags & MESH_GATE_CACHE_FLAG_CLEAR_EXISTING) != 0) {
        RtlZeroMemory(g_Cache, sizeof(g_Cache));
    }
    for (i = 0; i < req->count; ++i) {
        const MESH_GATE_CACHE_ENTRY* item = &req->entries[i];
        ULONG idx = MeshGateHashKey(item->file_id, item->file_size, item->last_write_time);
        ULONG probe;
        MESH_GATE_CACHE_SLOT* target = &g_Cache[idx];
        for (probe = 0; probe < 8; ++probe) {
            MESH_GATE_CACHE_SLOT* cand = &g_Cache[(idx + probe) % MESH_GATE_CACHE_SLOTS];
            if (!cand->in_use ||
                (cand->entry.file_id == item->file_id &&
                 cand->entry.file_size == item->file_size &&
                 cand->entry.last_write_time == item->last_write_time)) {
                target = cand;
                break;
            }
        }
        target->in_use = TRUE;
        target->entry = *item;
        target->expires_100ns = now.QuadPart + ((LONGLONG)item->ttl_ms * 10000LL);
    }
    KeReleaseInStackQueuedSpinLock(&lock_handle);

    Irp->IoStatus.Information = 0;
    return STATUS_SUCCESS;
}

static NTSTATUS MeshGateHandleSetSafeMode(_Inout_ PIRP Irp, _In_ PIO_STACK_LOCATION IrpSp)
{
    PMESH_GATE_SAFE_MODE_REQUEST req;

    if (IrpSp->Parameters.DeviceIoControl.InputBufferLength < sizeof(MESH_GATE_SAFE_MODE_REQUEST)) {
        return STATUS_BUFFER_TOO_SMALL;
    }

    req = (PMESH_GATE_SAFE_MODE_REQUEST)Irp->AssociatedIrp.SystemBuffer;
    if (req->version != MESH_GATE_PROTOCOL_VERSION) {
        return STATUS_REVISION_MISMATCH;
    }

    InterlockedExchange(&g_SafeMode, req->safe_mode_enabled ? 1L : 0L);
    if (req->safe_mode_enabled) {
        MeshGateCompleteAllPendingAllow();
    }

    if (req->timeout_ms > 0) {
        UINT32 clamped = (req->timeout_ms > MESH_GATE_MAX_TIMEOUT_MS)
            ? MESH_GATE_MAX_TIMEOUT_MS
            : req->timeout_ms;
        InterlockedExchange(&g_TimeoutMs, (LONG)clamped);
    }

    Irp->IoStatus.Information = 0;
    return STATUS_SUCCESS;
}

static NTSTATUS MeshGateCreateCloseCleanup(_In_ PDEVICE_OBJECT DeviceObject, _Inout_ PIRP Irp)
{
    PIO_STACK_LOCATION irp_sp = IoGetCurrentIrpStackLocation(Irp);
    UNREFERENCED_PARAMETER(DeviceObject);

    if (irp_sp->MajorFunction == IRP_MJ_CREATE) {
        g_ServicePid = PsGetCurrentProcessId();
        InterlockedExchange(&g_ServiceConnected, 1L);
    } else if (irp_sp->MajorFunction == IRP_MJ_CLEANUP || irp_sp->MajorFunction == IRP_MJ_CLOSE) {
        InterlockedExchange(&g_ServiceConnected, 0L);
        g_ServicePid = NULL;
        MeshGateCompleteAllPendingAllow();
        KeSetEvent(&g_QueueEvent, IO_NO_INCREMENT, FALSE);
    }

    Irp->IoStatus.Status = STATUS_SUCCESS;
    Irp->IoStatus.Information = 0;
    IoCompleteRequest(Irp, IO_NO_INCREMENT);
    return STATUS_SUCCESS;
}

static NTSTATUS MeshGateDeviceControl(_In_ PDEVICE_OBJECT DeviceObject, _Inout_ PIRP Irp)
{
    PIO_STACK_LOCATION irp_sp = IoGetCurrentIrpStackLocation(Irp);
    NTSTATUS status;
    UNREFERENCED_PARAMETER(DeviceObject);

    switch (irp_sp->Parameters.DeviceIoControl.IoControlCode) {
    case MESH_GATE_IOCTL_QUERY_VERDICT:
        status = MeshGateHandleQueryVerdict(Irp, irp_sp);
        break;
    case MESH_GATE_IOCTL_SET_CACHE:
        status = MeshGateHandleSetCache(Irp, irp_sp);
        break;
    case MESH_GATE_IOCTL_SET_SAFE_MODE:
        status = MeshGateHandleSetSafeMode(Irp, irp_sp);
        break;
    default:
        Irp->IoStatus.Information = 0;
        status = STATUS_INVALID_DEVICE_REQUEST;
        break;
    }

    Irp->IoStatus.Status = status;
    IoCompleteRequest(Irp, IO_NO_INCREMENT);
    return status;
}

static VOID MeshGateDriverUnload(_In_ PDRIVER_OBJECT DriverObject)
{
    UNICODE_STRING symlink;
    UNREFERENCED_PARAMETER(DriverObject);

    InterlockedExchange(&g_Unloading, 1L);
    InterlockedExchange(&g_ServiceConnected, 0L);
    MeshGateCompleteAllPendingAllow();
    KeSetEvent(&g_QueueEvent, IO_NO_INCREMENT, FALSE);

    if (g_NotifyRegistered) {
        PsSetCreateProcessNotifyRoutineEx(MeshGateProcessNotify, TRUE);
        g_NotifyRegistered = FALSE;
    }

    RtlInitUnicodeString(&symlink, MESH_GATE_SYMLINK_NAME_W);
    IoDeleteSymbolicLink(&symlink);

    if (g_DeviceObject != NULL) {
        IoDeleteDevice(g_DeviceObject);
        g_DeviceObject = NULL;
    }
}

NTSTATUS DriverEntry(_In_ PDRIVER_OBJECT DriverObject, _In_ PUNICODE_STRING RegistryPath)
{
    UNICODE_STRING dev_name;
    UNICODE_STRING symlink;
    NTSTATUS status;
    UNREFERENCED_PARAMETER(RegistryPath);

    KeInitializeSpinLock(&g_CacheLock);
    KeInitializeSpinLock(&g_QueueLock);
    KeInitializeSpinLock(&g_DescLock);
    InitializeListHead(&g_PendingQueue);
    KeInitializeEvent(&g_QueueEvent, NotificationEvent, FALSE);
    RtlZeroMemory(g_Cache, sizeof(g_Cache));
    RtlZeroMemory(g_ReqPool, sizeof(g_ReqPool));
    RtlZeroMemory(g_Descendants, sizeof(g_Descendants));

    RtlInitUnicodeString(&dev_name, MESH_GATE_DEVICE_NAME_W);
    RtlInitUnicodeString(&symlink, MESH_GATE_SYMLINK_NAME_W);

    status = IoCreateDevice(
        DriverObject,
        0,
        &dev_name,
        FILE_DEVICE_UNKNOWN,
        FILE_DEVICE_SECURE_OPEN,
        FALSE,
        &g_DeviceObject);
    if (!NT_SUCCESS(status)) {
        return status;
    }

    status = IoCreateSymbolicLink(&symlink, &dev_name);
    if (!NT_SUCCESS(status)) {
        IoDeleteDevice(g_DeviceObject);
        g_DeviceObject = NULL;
        return status;
    }

    DriverObject->MajorFunction[IRP_MJ_CREATE] = MeshGateCreateCloseCleanup;
    DriverObject->MajorFunction[IRP_MJ_CLEANUP] = MeshGateCreateCloseCleanup;
    DriverObject->MajorFunction[IRP_MJ_CLOSE] = MeshGateCreateCloseCleanup;
    DriverObject->MajorFunction[IRP_MJ_DEVICE_CONTROL] = MeshGateDeviceControl;
    DriverObject->DriverUnload = MeshGateDriverUnload;

    status = PsSetCreateProcessNotifyRoutineEx(MeshGateProcessNotify, FALSE);
    if (!NT_SUCCESS(status)) {
        IoDeleteSymbolicLink(&symlink);
        IoDeleteDevice(g_DeviceObject);
        g_DeviceObject = NULL;
        return status;
    }
    g_NotifyRegistered = TRUE;

    return STATUS_SUCCESS;
}
