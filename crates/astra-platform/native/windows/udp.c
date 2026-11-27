// Application identity comes from an ALE filter. Only datagrams of tagged
// flows are absorbed. A broker can return payloads only on its own live flows.
#include <ntddk.h>
#include <fwpsk.h>
#include <wdmsec.h>

#define TAG 'uRsA'
#define CTL(n) CTL_CODE(FILE_DEVICE_NETWORK, 0x800 + (n), METHOD_BUFFERED, FILE_READ_DATA | FILE_WRITE_DATA)
#define MAX_BODY 65527
#define MAX_QUEUE 256
#define MAX_QUEUE_BYTES (16u * 1024u * 1024u)
#define MAX_FLOWS 8192
#define MAX_BROKERS 64
#define MEM(n) ExAllocatePool2(POOL_FLAG_NON_PAGED, (n), TAG)

static const GUID device_class = {
    0xd867973a, 0x895f, 0x4b21, {0xab, 0x44, 0x59, 0x79, 0xcf, 0x34, 0x03, 0x76}};
static const GUID keys[] = {{0x7c593b11, 0xf1de, 0x455a, {0x83, 0xaf, 0x7d, 0x77, 0xf0, 0xd6, 0x30, 0x01}},
                            {0x7c593b11, 0xf1de, 0x455a, {0x83, 0xaf, 0x7d, 0x77, 0xf0, 0xd6, 0x30, 0x02}},
                            {0x7c593b11, 0xf1de, 0x455a, {0x83, 0xaf, 0x7d, 0x77, 0xf0, 0xd6, 0x30, 0x03}},
                            {0x7c593b11, 0xf1de, 0x455a, {0x83, 0xaf, 0x7d, 0x77, 0xf0, 0xd6, 0x30, 0x04}}};
static UNICODE_STRING link_name = RTL_CONSTANT_STRING(L"\\DosDevices\\Global\\AstraRouteUdp");
static UINT32 ids[4];
static HANDLE injection[2], pool;
static KSPIN_LOCK lock;
static LIST_ENTRY brokers, flows;
static LONG broker_count, flow_count, inject_count;
static ULONG queued_bytes;
static LONG64 serial;
static BOOLEAN linked;

// Fixed little-endian v1 ABI. IP addresses are in network order.
typedef struct
{
    UINT64 id;
    UINT32 binding, interface_index;
    UINT16 family, source_port, target_port, reserved;
    UCHAR source[16], target[16];
} Header;
C_ASSERT(sizeof(Header) == 56);
typedef struct
{
    LIST_ENTRY list;
    UINT64 wfp_id;
    UINT32 broker, compartment, subinterface;
    Header header;
} Flow;
typedef struct
{
    LIST_ENTRY list;
    ULONG size;
    Header header;
    UCHAR udp[1]; // buffer includes the UDP header
} Packet;
typedef struct
{
    LIST_ENTRY list, packets;
    UINT32 id, count, queued_bytes;
    HANDLE owner;
    PKEVENT ready;
} Broker;

static Broker *find_broker(UINT32 id)
{
    for (LIST_ENTRY *p = brokers.Flink; p != &brokers; p = p->Flink)
    {
        Broker *b = CONTAINING_RECORD(p, Broker, list);
        if (b->id == id)
            return b;
    }
    return NULL;
}

static void NTAPI establish(const FWPS_INCOMING_VALUES0 *v, const FWPS_INCOMING_METADATA_VALUES0 *m,
                            void *data, const void *cc, const FWPS_FILTER1 *filter, UINT64 ctx,
                            FWPS_CLASSIFY_OUT0 *out)
{
    UNREFERENCED_PARAMETER(data);
    UNREFERENCED_PARAMETER(cc);
    UNREFERENCED_PARAMETER(ctx);
    if (out->rights & FWPS_RIGHT_ACTION_WRITE)
        out->actionType = FWP_ACTION_CONTINUE;
    if (v->incomingValue[FWPS_FIELD_ALE_FLOW_ESTABLISHED_V4_DIRECTION].value.uint32 != FWP_DIRECTION_OUTBOUND)
        return;
    BOOLEAN v6 = v->layerId == FWPS_LAYER_ALE_FLOW_ESTABLISHED_V6;
    const FWP_VALUE0 *local = &v->incomingValue[FWPS_FIELD_ALE_FLOW_ESTABLISHED_V4_IP_LOCAL_ADDRESS].value;
    const FWP_VALUE0 *remote = &v->incomingValue[FWPS_FIELD_ALE_FLOW_ESTABLISHED_V4_IP_REMOTE_ADDRESS].value;
    if (!FWPS_IS_METADATA_FIELD_PRESENT(m, FWPS_METADATA_FIELD_FLOW_HANDLE))
        return;
    Flow *f = MEM(sizeof(*f));
    if (!f)
    {
        FwpsFlowAbort0(m->flowHandle);
        return;
    }
    f->header.id = (UINT64)InterlockedIncrement64(&serial);
    f->header.binding = (UINT32)filter->context;
    f->broker = (UINT32)(filter->context >> 32);
    f->header.family = v6 ? AF_INET6 : AF_INET;
    f->wfp_id = m->flowHandle;
    f->header.source_port = v->incomingValue[FWPS_FIELD_ALE_FLOW_ESTABLISHED_V4_IP_LOCAL_PORT].value.uint16;
    f->header.target_port = v->incomingValue[FWPS_FIELD_ALE_FLOW_ESTABLISHED_V4_IP_REMOTE_PORT].value.uint16;
    if (v6)
    {
        RtlCopyMemory(f->header.source, local->byteArray16->byteArray16, 16);
        RtlCopyMemory(f->header.target, remote->byteArray16->byteArray16, 16);
    }
    else
    {
        UINT32 src = RtlUlongByteSwap(local->uint32), dst = RtlUlongByteSwap(remote->uint32);
        RtlCopyMemory(f->header.source, &src, 4);
        RtlCopyMemory(f->header.target, &dst, 4);
    }
    KIRQL irql;
    KeAcquireSpinLock(&lock, &irql);
    Broker *owner = find_broker(f->broker);
    if (owner && FWPS_IS_METADATA_FIELD_PRESENT(m, FWPS_METADATA_FIELD_PROCESS_ID) &&
        (UINT64)(ULONG_PTR)owner->owner == m->processId)
    {
        KeReleaseSpinLock(&lock, irql);
        ExFreePoolWithTag(f, TAG);
        return;
    }
    if (flow_count >= MAX_FLOWS || !owner)
    {
        KeReleaseSpinLock(&lock, irql);
        ExFreePoolWithTag(f, TAG);
        FwpsFlowAbort0(m->flowHandle);
        return;
    }
    ++flow_count;
    InsertTailList(&flows, &f->list);
    KeReleaseSpinLock(&lock, irql);
    NTSTATUS status = FwpsFlowAssociateContext0(
        m->flowHandle, v6 ? FWPS_LAYER_DATAGRAM_DATA_V6 : FWPS_LAYER_DATAGRAM_DATA_V4, ids[2 + v6],
        (UINT64)(ULONG_PTR)f);
    if (!NT_SUCCESS(status))
    {
        KeAcquireSpinLock(&lock, &irql);
        RemoveEntryList(&f->list);
        --flow_count;
        KeReleaseSpinLock(&lock, irql);
        ExFreePoolWithTag(f, TAG);
        FwpsFlowAbort0(m->flowHandle);
    }
}

static void NTAPI forget(UINT16 layer, UINT32 id, UINT64 ctx)
{
    UNREFERENCED_PARAMETER(layer);
    UNREFERENCED_PARAMETER(id);
    Flow *f = (Flow *)(ULONG_PTR)ctx;
    KIRQL irql;
    KeAcquireSpinLock(&lock, &irql);
    RemoveEntryList(&f->list);
    --flow_count;
    KeReleaseSpinLock(&lock, irql);
    ExFreePoolWithTag(f, TAG);
}

static void NTAPI datagram(const FWPS_INCOMING_VALUES0 *v, const FWPS_INCOMING_METADATA_VALUES0 *m,
                           void *data, const void *cc, const FWPS_FILTER1 *filter, UINT64 ctx,
                           FWPS_CLASSIFY_OUT0 *out)
{
    UNREFERENCED_PARAMETER(cc);
    UNREFERENCED_PARAMETER(filter);
    if (!(out->rights & FWPS_RIGHT_ACTION_WRITE))
        return;
    if (!ctx ||
        v->incomingValue[FWPS_FIELD_DATAGRAM_DATA_V4_DIRECTION].value.uint32 != FWP_DIRECTION_OUTBOUND)
    {
        out->actionType = FWP_ACTION_CONTINUE;
        return;
    }
    out->actionType = FWP_ACTION_BLOCK;
    out->flags |= FWPS_CLASSIFY_OUT_FLAG_ABSORB;
    out->rights &= ~FWPS_RIGHT_ACTION_WRITE;
    Flow *f = (Flow *)(ULONG_PTR)ctx;
    for (NET_BUFFER_LIST *nbl = data; nbl; nbl = NET_BUFFER_LIST_NEXT_NBL(nbl))
    {
        for (NET_BUFFER *nb = NET_BUFFER_LIST_FIRST_NB(nbl); nb; nb = NET_BUFFER_NEXT_NB(nb))
        {
            ULONG n = NET_BUFFER_DATA_LENGTH(nb);
            if (n < 8 || n > MAX_BODY + 8)
                continue;
            Packet *p = MEM(FIELD_OFFSET(Packet, udp) + n);
            if (!p)
                continue;
            UCHAR *udp = NdisGetDataBuffer(nb, n, p->udp, 1, 0);
            if (!udp || (((ULONG)udp[4] << 8) | udp[5]) != n)
            {
                ExFreePoolWithTag(p, TAG);
                continue;
            }
            if (udp != p->udp)
                RtlCopyMemory(p->udp, udp, n);
            p->size = n - 8;
            KIRQL irql;
            KeAcquireSpinLock(&lock, &irql);
            Broker *b = find_broker(f->broker);
            if (b && b->count < MAX_QUEUE && queued_bytes + n <= MAX_QUEUE_BYTES)
            {
                f->header.interface_index =
                    v->incomingValue[FWPS_FIELD_DATAGRAM_DATA_V4_INTERFACE_INDEX].value.uint32;
                f->subinterface =
                    v->incomingValue[FWPS_FIELD_DATAGRAM_DATA_V4_SUB_INTERFACE_INDEX].value.uint32;
                f->compartment = m->compartmentId;
                p->header = f->header;
                InsertTailList(&b->packets, &p->list);
                ++b->count;
                b->queued_bytes += n;
                queued_bytes += n;
                p = NULL;
                if (b->ready)
                    KeSetEvent(b->ready, IO_NO_INCREMENT, FALSE);
            }
            KeReleaseSpinLock(&lock, irql);
            if (p)
                ExFreePoolWithTag(p, TAG);
        }
    }
}

typedef struct
{
    PMDL mdl;
    UCHAR bytes[1];
} Reply;
static void NTAPI injected(void *context, NET_BUFFER_LIST *nbl, BOOLEAN dispatch)
{
    UNREFERENCED_PARAMETER(dispatch);
    Reply *r = context;
    FwpsFreeNetBufferList0(nbl);
    IoFreeMdl(r->mdl);
    ExFreePoolWithTag(r, TAG);
    InterlockedDecrement(&inject_count);
}
static NTSTATUS reply(Broker *b, const UCHAR *input, ULONG size)
{
    if (size < 8 || size > MAX_BODY + 8)
        return STATUS_INVALID_PARAMETER;
    UINT64 id;
    RtlCopyMemory(&id, input, 8);
    Header h = {0};
    UINT32 compartment = 0, sub = 0;
    KIRQL irql;
    KeAcquireSpinLock(&lock, &irql);
    for (LIST_ENTRY *p = flows.Flink; p != &flows; p = p->Flink)
    {
        Flow *f = CONTAINING_RECORD(p, Flow, list);
        if (f->broker == b->id && f->header.id == id)
        {
            h = f->header;
            compartment = f->compartment;
            sub = f->subinterface;
            break;
        }
    }
    KeReleaseSpinLock(&lock, irql);
    if (!h.id)
        return STATUS_NOT_FOUND;
    if (h.family == AF_INET && size > 65515)
        return STATUS_INVALID_PARAMETER;
    if (InterlockedIncrement(&inject_count) > MAX_QUEUE)
    {
        InterlockedDecrement(&inject_count);
        return STATUS_DEVICE_BUSY;
    }
    NTSTATUS status = STATUS_INSUFFICIENT_RESOURCES;
    Reply *r = MEM(FIELD_OFFSET(Reply, bytes) + 40 + size);
    NET_BUFFER_LIST *nbl = NULL;
    if (!r)
        goto fail;
    UCHAR *udp = r->bytes + 40;
    udp[0] = (UCHAR)(h.target_port >> 8);
    udp[1] = (UCHAR)h.target_port;
    udp[2] = (UCHAR)(h.source_port >> 8);
    udp[3] = (UCHAR)h.source_port;
    udp[4] = (UCHAR)(size >> 8);
    udp[5] = (UCHAR)size;
    RtlCopyMemory(udp + 8, input + 8, size - 8);
    r->mdl = IoAllocateMdl(r->bytes, 40 + size, FALSE, FALSE, NULL);
    if (!r->mdl)
        goto fail;
    MmBuildMdlForNonPagedPool(r->mdl);
    status = FwpsAllocateNetBufferAndNetBufferList0(pool, 0, 0, r->mdl, 40, size, &nbl);
    if (!NT_SUCCESS(status))
        goto fail;
    status = FwpsConstructIpHeaderForTransportPacket0(nbl, 0, h.family, h.target, h.source, IPPROTO_UDP, 0,
                                                      NULL, 0, 0, NULL, h.interface_index, sub);
    if (!NT_SUCCESS(status))
        goto fail;
    status = FwpsInjectTransportReceiveAsync0(injection[h.family == AF_INET6], NULL, NULL, 0, h.family,
                                              compartment, h.interface_index, sub, nbl, injected, r);
    if (NT_SUCCESS(status))
        return status;
fail:
    if (nbl)
        FwpsFreeNetBufferList0(nbl);
    if (r)
    {
        if (r->mdl)
            IoFreeMdl(r->mdl);
        ExFreePoolWithTag(r, TAG);
    }
    InterlockedDecrement(&inject_count);
    return status;
}

static void detach_flows(BOOLEAN all, UINT32 broker)
{
    for (;;)
    {
        UINT64 flow = 0;
        BOOLEAN v6 = FALSE;
        KIRQL irql;
        KeAcquireSpinLock(&lock, &irql);
        for (LIST_ENTRY *p = flows.Flink; p != &flows; p = p->Flink)
        {
            Flow *f = CONTAINING_RECORD(p, Flow, list);
            if (all || f->broker == broker)
            {
                flow = f->wfp_id;
                v6 = f->header.family == AF_INET6;
                break;
            }
        }
        KeReleaseSpinLock(&lock, irql);
        if (!flow)
            break;
        NTSTATUS status = FwpsFlowRemoveContext0(
            flow, v6 ? FWPS_LAYER_DATAGRAM_DATA_V6 : FWPS_LAYER_DATAGRAM_DATA_V4, ids[2 + v6]);
        if (status != STATUS_SUCCESS)
        {
            LARGE_INTEGER tick;
            tick.QuadPart = -10000;
            KeDelayExecutionThread(KernelMode, FALSE, &tick);
        }
    }
}

static NTSTATUS dispatch_irp(PDEVICE_OBJECT device, PIRP irp)
{
    UNREFERENCED_PARAMETER(device);
    PIO_STACK_LOCATION io = IoGetCurrentIrpStackLocation(irp);
    Broker *b = io->FileObject->FsContext;
    KIRQL irql;
    NTSTATUS status = STATUS_SUCCESS;
    ULONG_PTR count = 0;
    void *buffer = irp->AssociatedIrp.SystemBuffer;
    ULONG out = io->Parameters.DeviceIoControl.OutputBufferLength;
    switch (io->MajorFunction)
    {
    case IRP_MJ_CREATE:
        if (io->FileObject->FileName.Length)
        {
            status = STATUS_OBJECT_NAME_NOT_FOUND;
            break;
        }
        b = MEM(sizeof(*b));
        if (!b)
        {
            status = STATUS_INSUFFICIENT_RESOURCES;
            break;
        }
        b->owner = PsGetCurrentProcessId();
        b->id = (UINT32)InterlockedIncrement64(&serial);
        InitializeListHead(&b->packets);
        KeAcquireSpinLock(&lock, &irql);
        if (broker_count >= MAX_BROKERS)
            status = STATUS_DEVICE_BUSY;
        else
        {
            InsertTailList(&brokers, &b->list);
            ++broker_count;
            io->FileObject->FsContext = b;
        }
        KeReleaseSpinLock(&lock, irql);
        if (!NT_SUCCESS(status))
            ExFreePoolWithTag(b, TAG);
        break;
    case IRP_MJ_CLOSE:
        if (!b)
            break;
        KeAcquireSpinLock(&lock, &irql);
        RemoveEntryList(&b->list);
        --broker_count;
        queued_bytes -= b->queued_bytes;
        KeReleaseSpinLock(&lock, irql);
        detach_flows(FALSE, b->id);
        while (!IsListEmpty(&b->packets))
        {
            LIST_ENTRY *e = RemoveHeadList(&b->packets);
            ExFreePoolWithTag(CONTAINING_RECORD(e, Packet, list), TAG);
        }
        if (b->ready)
            ObDereferenceObject(b->ready);
        ExFreePoolWithTag(b, TAG);
        break;
    case IRP_MJ_DEVICE_CONTROL:
        if (!b)
        {
            status = STATUS_INVALID_HANDLE;
            break;
        }
        switch (io->Parameters.DeviceIoControl.IoControlCode)
        {
        case CTL(0):
            if (out < 4)
                status = STATUS_BUFFER_TOO_SMALL;
            else
            {
                RtlCopyMemory(buffer, &b->id, 4);
                count = 4;
            }
            break;
        case CTL(1): {
            Packet *p = NULL;
            KeAcquireSpinLock(&lock, &irql);
            if (!IsListEmpty(&b->packets))
            {
                p = CONTAINING_RECORD(b->packets.Flink, Packet, list);
                if (out < sizeof(Header) + p->size)
                {
                    status = STATUS_BUFFER_TOO_SMALL;
                    p = NULL;
                }
                else
                {
                    RemoveEntryList(&p->list);
                    --b->count;
                    b->queued_bytes -= p->size + 8;
                    queued_bytes -= p->size + 8;
                    if (!b->count && b->ready)
                        KeClearEvent(b->ready);
                }
            }
            KeReleaseSpinLock(&lock, irql);
            if (p)
            {
                RtlCopyMemory(buffer, &p->header, sizeof(Header));
                RtlCopyMemory((UCHAR *)buffer + sizeof(Header), p->udp + 8, p->size);
                count = sizeof(Header) + p->size;
                ExFreePoolWithTag(p, TAG);
            }
            break;
        }
        case CTL(3): {
            if (io->Parameters.DeviceIoControl.InputBufferLength != sizeof(HANDLE))
            {
                status = STATUS_INVALID_PARAMETER;
                break;
            }
            HANDLE handle;
            PKEVENT event = NULL;
            RtlCopyMemory(&handle, buffer, sizeof(handle));
            status = ObReferenceObjectByHandle(handle, EVENT_MODIFY_STATE, *ExEventObjectType,
                                               irp->RequestorMode, (void **)&event, NULL);
            if (!NT_SUCCESS(status))
                break;
            KeAcquireSpinLock(&lock, &irql);
            if (b->ready)
                status = STATUS_DEVICE_BUSY;
            else
            {
                b->ready = event;
                event = NULL;
                if (b->count)
                    KeSetEvent(b->ready, IO_NO_INCREMENT, FALSE);
            }
            KeReleaseSpinLock(&lock, irql);
            if (event)
                ObDereferenceObject(event);
            break;
        }
        case CTL(2):
            status = reply(b, buffer, io->Parameters.DeviceIoControl.InputBufferLength);
            break;
        default:
            status = STATUS_INVALID_DEVICE_REQUEST;
        }
        break;
    default:
        status = STATUS_INVALID_DEVICE_REQUEST;
    }
    irp->IoStatus.Status = status;
    irp->IoStatus.Information = count;
    IoCompleteRequest(irp, IO_NO_INCREMENT);
    return status;
}

static NTSTATUS NTAPI notify(FWPS_CALLOUT_NOTIFY_TYPE t, const GUID *id, FWPS_FILTER1 *f)
{
    UNREFERENCED_PARAMETER(t);
    UNREFERENCED_PARAMETER(id);
    UNREFERENCED_PARAMETER(f);
    return STATUS_SUCCESS;
}

void udp_stop(void)
{
    if (linked)
    {
        IoDeleteSymbolicLink(&link_name);
        linked = FALSE;
    }
    for (int i = 0; i < 2; i++)
        if (ids[i])
            FwpsCalloutUnregisterById0(ids[i]);
    // No new flow associations after the establishment callouts unregister.
    detach_flows(TRUE, 0);
    for (int i = 2; i < 4; i++)
        if (ids[i])
            FwpsCalloutUnregisterById0(ids[i]);
    for (int i = 0; i < 2; i++)
        if (injection[i])
            FwpsInjectionHandleDestroy0(injection[i]);
    if (pool)
        NdisFreeNetBufferListPool(pool);
}

NTSTATUS udp_start(PDRIVER_OBJECT driver, PDEVICE_OBJECT *device)
{
    UNICODE_STRING name = RTL_CONSTANT_STRING(L"\\Device\\AstraRouteUdp");
    UNICODE_STRING sddl = RTL_CONSTANT_STRING(L"D:P(A;;GA;;;SY)(A;;GA;;;BA)");
    InitializeListHead(&brokers);
    InitializeListHead(&flows);
    KeInitializeSpinLock(&lock);
    NTSTATUS status = IoCreateDeviceSecure(driver, 0, &name, FILE_DEVICE_NETWORK, FILE_DEVICE_SECURE_OPEN,
                                           FALSE, &sddl, &device_class, device);
    if (!NT_SUCCESS(status))
        return status;
    driver->MajorFunction[IRP_MJ_CREATE] = dispatch_irp;
    driver->MajorFunction[IRP_MJ_CLOSE] = dispatch_irp;
    driver->MajorFunction[IRP_MJ_DEVICE_CONTROL] = dispatch_irp;
    NET_BUFFER_LIST_POOL_PARAMETERS params = {0};
    params.Header.Type = NDIS_OBJECT_TYPE_DEFAULT;
    params.Header.Revision = NET_BUFFER_LIST_POOL_PARAMETERS_REVISION_1;
    params.Header.Size = sizeof(params);
    params.fAllocateNetBuffer = TRUE;
    params.PoolTag = TAG;
    pool = NdisAllocateNetBufferListPool(NULL, &params);
    if (!pool)
        return STATUS_INSUFFICIENT_RESOURCES;
    for (int i = 0; i < 2; i++)
    {
        status =
            FwpsInjectionHandleCreate0(i ? AF_INET6 : AF_INET, FWPS_INJECTION_TYPE_TRANSPORT, &injection[i]);
        if (!NT_SUCCESS(status))
            return status;
    }
    for (int i = 0; i < 4; i++)
    {
        FWPS_CALLOUT1 c = {0};
        c.calloutKey = keys[i];
        c.notifyFn = notify;
        if (i < 2)
            c.classifyFn = establish;
        else
        {
            c.classifyFn = datagram;
            c.flowDeleteFn = forget;
            c.flags = FWP_CALLOUT_FLAG_CONDITIONAL_ON_FLOW;
        }
        status = FwpsCalloutRegister1(*device, &c, &ids[i]);
        if (!NT_SUCCESS(status))
            return status;
    }
    status = IoCreateSymbolicLink(&link_name, &name);
    linked = NT_SUCCESS(status);
    return status;
}
