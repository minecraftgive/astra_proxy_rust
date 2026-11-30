use super::ffi::{Addr, Events, TcpInfo, UdpInfo};
use super::{
    socket_address, state, Datagram, Pending, Policy, Reply, State, TcpContext, UdpEndpoint,
};
use std::{
    collections::{hash_map::Entry, HashMap},
    ffi::c_void,
    sync::Arc,
    time::{Duration, Instant},
};

const NF_BLOCK: u32 = 1;
// NF_UDP_OPTIONS contains two 32-bit fields and a trailing byte in the SDK ABI.
const EMPTY_OPTIONS: [u8; 9] = [0; 9];
const MAX_PENDING_TCP: usize = 8192;
pub(super) const PENDING_LIFETIME: Duration = Duration::from_secs(30);

extern "C" fn thread_event() {}
extern "C" fn ready(_: u64) {}
unsafe extern "C" fn tcp_connected(_: u64, _: *mut TcpInfo) {}
unsafe extern "C" fn udp_request(_: u64, _: *mut c_void) {}
unsafe extern "C" fn udp_created(id: u64, info: *mut UdpInfo) {
    let (Some(state), Some(info)) = (state(), unsafe { info.as_ref() }) else {
        return;
    };
    // Inspect the owner while it still exists. A one-shot sender can exit
    // before the SDK dispatches the queued UDP send event.
    if crate::process_routing::owner::own_process(info.pid) {
        return;
    }
    let Ok(path) = state.image_path(info.pid) else {
        return;
    };
    let key = super::path_key(&path);
    if let Some(policy) = state.policies.get(&key) {
        let _ = remember_udp(&state, id, info, policy);
    } else if state
        .policies
        .keys()
        .any(|p| p.rsplit('\\').next() == key.rsplit('\\').next())
    {
        // A long selected image path may require a basename mask in the SDK.
        // Bypass a same-name control before its owner closes the socket or exits.
        unsafe {
            (state.api.udp_disable)(id);
        }
    }
}

fn redirect(
    id: u64,
    info: &mut TcpInfo,
    policy: &Policy,
    pending: &mut HashMap<(u32, bool, u16), Pending>,
) -> Option<()> {
    let port = policy.port?;
    let destination = socket_address(&info.remote)?;
    let local = socket_address(&info.local)?;
    if port == 0 || local.port() == 0 || local.is_ipv4() != destination.is_ipv4() {
        return None;
    }
    let now = Instant::now();
    if pending.len() >= MAX_PENDING_TCP {
        pending.retain(|_, record| now.duration_since(record.created) < PENDING_LIFETIME);
        if pending.len() >= MAX_PENDING_TCP {
            return None;
        }
    }
    let key = (policy.binding, local.is_ipv4(), local.port());
    let record = Pending {
        endpoint: id,
        local,
        context: TcpContext {
            source_pid: info.pid,
            destination,
        },
        created: now,
    };
    match pending.entry(key) {
        Entry::Vacant(entry) => {
            entry.insert(record);
        }
        Entry::Occupied(mut entry)
            if now.duration_since(entry.get().created) >= PENDING_LIFETIME =>
        {
            entry.insert(record);
        }
        // A second request for this tuple must never take over the first connection.
        Entry::Occupied(_) => return None,
    }
    let mut address = [0; 28];
    address[..2].copy_from_slice(&info.remote[..2]);
    address[2..4].copy_from_slice(&port.to_be_bytes());
    if local.is_ipv4() {
        address[4..8].copy_from_slice(&[127, 0, 0, 1]);
    } else {
        address[23] = 1;
    }
    info.remote = address;
    // NetFilter's WFP driver uses this field to identify the local proxy after redirection.
    info.pid = std::process::id();
    Some(())
}

unsafe extern "C" fn tcp_request(id: u64, info: *mut TcpInfo) {
    let (Some(state), Some(info)) = (state(), unsafe { info.as_mut() }) else {
        return;
    };
    match state.policy(info.pid) {
        Ok(None) => {}
        Ok(Some(policy)) => {
            let mut pending = state.tcp.lock().unwrap_or_else(|e| e.into_inner());
            if redirect(id, info, policy, &mut pending).is_none() {
                info.flags = NF_BLOCK;
            }
        }
        Err(_) => info.flags = NF_BLOCK,
    }
}

unsafe extern "C" fn tcp_closed(id: u64, _: *mut TcpInfo) {
    if let Some(state) = state() {
        state
            .tcp
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|_, record| record.endpoint != id);
    }
}

unsafe extern "C" fn tcp_send(id: u64, data: *const u8, len: i32) {
    if let Some(state) = state() {
        unsafe {
            (state.api.tcp_send)(id, data, len);
        }
    }
}

unsafe extern "C" fn tcp_receive(id: u64, data: *const u8, len: i32) {
    if let Some(state) = state() {
        unsafe {
            (state.api.tcp_recv)(id, data, len);
        }
    }
}

fn udp_route(state: &State, id: u64) -> Result<Option<UdpEndpoint>, ()> {
    if let Some(endpoint) = state
        .endpoints
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&id)
    {
        return Ok(Some(endpoint.clone()));
    }
    // Sockets may predate initialization, and connected and unconnected UDP
    // both use this event path. Query the actual SDK endpoint, never a port-to-PID guess.
    let mut info = UdpInfo::default();
    if unsafe { (state.api.udp_info)(id, &mut info) } != 0 {
        return Err(());
    }
    let Some(policy) = state.policy(info.pid).map_err(|_| ())? else {
        return Ok(None);
    };
    remember_udp(state, id, &info, policy).map(Some)
}

fn remember_udp(
    state: &State,
    id: u64,
    info: &UdpInfo,
    policy: &Policy,
) -> Result<UdpEndpoint, ()> {
    let source = socket_address(&info.local).ok_or(())?;
    let mut endpoints = state.endpoints.lock().unwrap_or_else(|e| e.into_inner());
    Ok(endpoints
        .entry(id)
        .or_insert_with(|| UdpEndpoint {
            binding: policy.binding,
            source,
            blocked: policy.port.is_none(),
            token: Arc::new(()),
        })
        .clone())
}

unsafe extern "C" fn udp_closed(id: u64, _: *mut UdpInfo) {
    if let Some(state) = state() {
        state
            .endpoints
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&id);
    }
}

// SDK buffers live only until the callback returns. A sockaddr_in is 16 bytes
// whereas sockaddr_in6 is 28 bytes. Read only the bytes belonging to the indicated family.
unsafe fn copy_peer(peer: *const u8) -> Option<Addr> {
    if peer.is_null() {
        return None;
    }
    let size = match unsafe { peer.cast::<u16>().read_unaligned() } {
        2 => 16,
        23 => 28,
        _ => return None,
    };
    let mut result = [0; 28];
    unsafe {
        std::ptr::copy_nonoverlapping(peer, result.as_mut_ptr(), size);
    }
    Some(result)
}

unsafe fn copy_options(options: *const u8) -> Option<Vec<u8>> {
    if options.is_null() {
        return Some(EMPTY_OPTIONS.to_vec());
    }
    // Packed NF_UDP_OPTIONS is flags:u32, optionsLength:i32, options[optionsLength].
    let count = unsafe { options.add(4).cast::<i32>().read_unaligned() };
    if !(0..=65_535).contains(&count) {
        return None;
    }
    let mut owned = unsafe { std::slice::from_raw_parts(options, 8 + count as usize) }.to_vec();
    if count == 0 {
        owned.push(0);
    }
    Some(owned)
}

fn nonnull_options(options: *const u8) -> *const u8 {
    if options.is_null() {
        EMPTY_OPTIONS.as_ptr()
    } else {
        options
    }
}

unsafe extern "C" fn udp_send(
    id: u64,
    peer: *const u8,
    data: *const u8,
    len: i32,
    options: *const u8,
) {
    let Some(state) = state() else { return };
    match udp_route(&state, id) {
        Ok(None) => unsafe {
            (state.api.udp_send)(id, peer, data, len, nonnull_options(options));
        },
        Err(()) => {}
        Ok(Some(route)) => {
            if route.blocked || !(0..=65_535).contains(&len) || (len != 0 && data.is_null()) {
                return;
            }
            let Ok(slot) = state.output.try_reserve() else {
                return;
            };
            let Some(peer) = (unsafe { copy_peer(peer) }) else {
                return;
            };
            let Some(destination) = socket_address(&peer) else {
                return;
            };
            let Some(options) = (unsafe { copy_options(options) }) else {
                return;
            };
            let bytes = if len == 0 {
                Vec::new()
            } else {
                unsafe { std::slice::from_raw_parts(data, len as usize) }.to_vec()
            };
            slot.send(Datagram {
                endpoint: id,
                binding: route.binding,
                source: route.source,
                destination,
                bytes,
                reply: Reply {
                    state: Arc::downgrade(&state),
                    endpoint: id,
                    peer,
                    options,
                    token: route.token,
                },
            });
        }
    }
}

unsafe extern "C" fn udp_receive(
    id: u64,
    peer: *const u8,
    data: *const u8,
    len: i32,
    options: *const u8,
) {
    let Some(state) = state() else { return };
    if matches!(
        udp_route(&state, id),
        Ok(None) | Ok(Some(UdpEndpoint { blocked: false, .. }))
    ) {
        unsafe {
            (state.api.udp_recv)(id, peer, data, len, nonnull_options(options));
        }
    }
}

pub(super) static EVENTS: Events = Events {
    start: thread_event,
    end: thread_event,
    tcp_request,
    tcp_connected,
    tcp_closed,
    tcp_recv: tcp_receive,
    tcp_send,
    tcp_can_recv: ready,
    tcp_can_send: ready,
    udp_created,
    udp_request,
    udp_closed,
    udp_recv: udp_receive,
    udp_send,
    udp_can_recv: ready,
    udp_can_send: ready,
};

#[cfg(test)]
mod tests {
    use super::*;

    fn ipv4(local_ip: [u8; 4]) -> TcpInfo {
        let mut address = [0; 28];
        address[..2].copy_from_slice(&2u16.to_ne_bytes());
        address[2..4].copy_from_slice(&51000u16.to_be_bytes());
        address[4..8].copy_from_slice(&local_ip);
        let mut remote = address;
        remote[2..4].copy_from_slice(&443u16.to_be_bytes());
        remote[4..8].copy_from_slice(&[192, 0, 2, 9]);
        TcpInfo {
            flags: 16,
            pid: 42,
            direction: 2,
            family: 2,
            local: address,
            remote,
        }
    }

    #[test]
    fn redirect_keeps_original_metadata_when_the_loopback_connection_changes_source_ip() {
        let policy = Policy {
            binding: 3,
            port: Some(8081),
        };
        for ip in [[0; 4], [192, 0, 2, 1]] {
            let mut pending = HashMap::new();
            let mut info = ipv4(ip);
            redirect(19, &mut info, &policy, &mut pending).unwrap();
            assert_eq!(
                socket_address(&info.remote),
                Some(([127, 0, 0, 1], 8081).into())
            );
            assert_eq!({ info.pid }, std::process::id());
            let saved = &pending[&(3, true, 51000)];
            assert_eq!(saved.local, (ip, 51000).into());
            assert_eq!(saved.context.destination, ([192, 0, 2, 9], 443).into());
            assert_eq!(saved.context.source_pid, 42);
            assert!(redirect(20, &mut ipv4(ip), &policy, &mut pending).is_none());
            assert_eq!(pending[&(3, true, 51000)].endpoint, 19);
        }
    }

    #[test]
    fn block_rule_never_creates_a_redirect() {
        let mut info = ipv4([0; 4]);
        let old = info.remote;
        let mut pending = HashMap::new();
        assert!(redirect(
            1,
            &mut info,
            &Policy {
                binding: 1,
                port: None
            },
            &mut pending
        )
        .is_none());
        assert!(pending.is_empty());
        assert_eq!(old, info.remote);
    }

    #[test]
    fn scoped_ipv6_destination_survives_redirection() {
        let mut info = ipv4([0; 4]);
        let mut remote = [0; 28];
        remote[..2].copy_from_slice(&23u16.to_ne_bytes());
        remote[2..4].copy_from_slice(&53u16.to_be_bytes());
        remote[8..10].copy_from_slice(&[0xfe, 0x80]);
        remote[23] = 2;
        remote[24..].copy_from_slice(&7u32.to_ne_bytes());
        info.family = 23;
        info.remote = remote;
        info.local = remote;
        let mut pending = HashMap::new();
        redirect(
            3,
            &mut info,
            &Policy {
                binding: 1,
                port: Some(9010),
            },
            &mut pending,
        )
        .unwrap();
        assert_eq!(
            socket_address(&info.remote),
            Some("[::1]:9010".parse().unwrap())
        );
        assert_eq!(
            pending[&(1, false, 53)].context.destination,
            "[fe80::2%7]:53".parse().unwrap()
        );
    }

    #[test]
    fn udp_metadata_is_copied_only_within_callback_buffers() {
        let mut address = [0; 16];
        address[..2].copy_from_slice(&2u16.to_ne_bytes());
        address[4..8].copy_from_slice(&[192, 0, 2, 7]);
        let peer = unsafe { copy_peer(address.as_ptr()) }.unwrap();
        address[7] = 8;
        assert_eq!(peer[7], 7);
        assert_eq!(address[7], 8);
        let mut options = [0; 11];
        options[4..8].copy_from_slice(&3i32.to_ne_bytes());
        options[8..].copy_from_slice(&[1, 2, 3]);
        let copied = unsafe { copy_options(options.as_ptr()) }.unwrap();
        options[4..8].copy_from_slice(&(-1i32).to_ne_bytes());
        assert!(unsafe { copy_options(options.as_ptr()) }.is_none());
        assert_eq!(copied[8..], [1, 2, 3]);
        assert_eq!(
            unsafe { copy_options(std::ptr::null()) }.unwrap(),
            EMPTY_OPTIONS
        );
    }
}
