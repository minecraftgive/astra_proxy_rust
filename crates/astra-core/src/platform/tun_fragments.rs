//! Reassemble fragmented UDP from the adapter before owner lookup and split
//! generated UDP replies at the adapter MTU. Each assembly is limited to one
//! IP datagram. A fixed entry count, lifetime and fragment count bound memory.
use anyhow::{ensure, Result};
use std::{
    borrow::Cow,
    collections::{BTreeMap, HashMap},
    net::IpAddr,
    time::{Duration, Instant},
};
const TTL: Duration = Duration::from_secs(30);
type Key = (IpAddr, IpAddr, u32);

struct Assembly {
    started: Instant,
    parts: BTreeMap<usize, Vec<u8>>,
    received: usize,
    end: Option<usize>,
}
#[derive(Default)]
pub(super) struct Reassembly(HashMap<Key, Assembly>);
impl Reassembly {
    pub(super) fn accept<'a>(&mut self, packet: &'a [u8]) -> Option<Cow<'a, [u8]>> {
        let (key, offset, more, data) = match packet.first()? >> 4 {
            4 => {
                let h = etherparse::Ipv4HeaderSlice::from_slice(packet).ok()?;
                if h.protocol().0 != 17 || !h.is_fragmenting_payload() {
                    return Some(Cow::Borrowed(packet));
                }
                (
                    (
                        IpAddr::V4(h.source_addr()),
                        IpAddr::V4(h.destination_addr()),
                        u32::from(h.identification()),
                    ),
                    usize::from(h.fragments_offset().value()) * 8,
                    h.more_fragments(),
                    packet.get(h.slice().len()..usize::from(h.total_len()))?,
                )
            }
            6 => {
                let h = etherparse::Ipv6HeaderSlice::from_slice(packet).ok()?;
                // Walk extension headers preceding the fragment header. Only
                // fragments whose payload starts with UDP are handled here.
                let mut next = h.next_header().0;
                let mut payload = packet.get(40..40 + usize::from(h.payload_length()))?;
                while matches!(next, 0 | 43 | 60) {
                    let n = (usize::from(*payload.get(1)?) + 1) * 8;
                    next = payload[0];
                    payload = payload.get(n..)?;
                }
                if next != 44 {
                    return Some(Cow::Borrowed(packet));
                }
                let frag = payload.get(..8)?;
                if frag[0] != 17 {
                    return Some(Cow::Borrowed(packet));
                }
                let field = u16::from_be_bytes([frag[2], frag[3]]);
                if field & 6 != 0 || frag[1] != 0 {
                    return None;
                }
                (
                    (
                        IpAddr::V6(h.source_addr()),
                        IpAddr::V6(h.destination_addr()),
                        u32::from_be_bytes(frag[4..8].try_into().ok()?),
                    ),
                    usize::from(field & 0xfff8),
                    field & 1 != 0,
                    &payload[8..],
                )
            }
            _ => return None,
        };
        // RFC 6946 atomic IPv6 fragments are independent of an in-flight
        // datagram that happens to reuse the same identification.
        if !more && offset == 0 {
            return udp_packet(key, data);
        }
        let end = offset.checked_add(data.len())?;
        if data.is_empty()
            || end > if key.0.is_ipv4() { 65515 } else { 65535 }
            || (more && data.len() % 8 != 0)
        {
            self.0.remove(&key);
            return None;
        }
        let now = Instant::now();
        self.0
            .retain(|_, entry| now.duration_since(entry.started) < TTL);
        if !self.0.contains_key(&key) && self.0.len() >= 64 {
            return None;
        }
        let a = self.0.entry(key).or_insert_with(|| Assembly {
            started: now,
            parts: BTreeMap::new(),
            received: 0,
            end: None,
        });
        let overlaps = a
            .parts
            .range(..end)
            .next_back()
            .is_some_and(|(pos, part)| pos + part.len() > offset);
        let after_end = a
            .end
            .is_some_and(|last| end > last || (more && end == last));
        if overlaps
            || after_end
            || a.parts.len() >= 256
            || (!more && (a.end.is_some() || a.parts.range(end..).next().is_some()))
        {
            self.0.remove(&key);
            return None;
        }
        a.parts.insert(offset, data.to_vec());
        a.received += data.len();
        if !more {
            a.end = Some(end);
        }
        if a.end != Some(a.received) {
            return None;
        }
        let a = self.0.remove(&key)?;
        let mut udp = Vec::with_capacity(a.received);
        for part in a.parts.into_values() {
            udp.extend(part);
        }
        udp_packet(key, &udp)
    }
}

fn udp_packet(key: Key, udp: &[u8]) -> Option<Cow<'static, [u8]>> {
    if udp.len() < 8 || usize::from(u16::from_be_bytes([udp[4], udp[5]])) != udp.len() {
        return None;
    }
    // Keep the transport header and checksum supplied by the original socket.
    let mut whole = Vec::with_capacity(40 + udp.len());
    match (key.0, key.1) {
        (IpAddr::V4(s), IpAddr::V4(d)) => etherparse::Ipv4Header::new(
            udp.len() as u16,
            64,
            etherparse::IpNumber::UDP,
            s.octets(),
            d.octets(),
        )
        .ok()?
        .write(&mut whole)
        .ok()?,
        (IpAddr::V6(s), IpAddr::V6(d)) => {
            whole.extend(
                etherparse::Ipv6Header {
                    payload_length: udp.len() as u16,
                    next_header: etherparse::IpNumber::UDP,
                    hop_limit: 64,
                    source: s.octets(),
                    destination: d.octets(),
                    ..Default::default()
                }
                .to_bytes(),
            );
        }
        _ => return None,
    }
    whole.extend_from_slice(udp);
    Some(Cow::Owned(whole))
}

// Input is a locally generated UDP packet with a minimal IP header.
pub(super) fn split(packet: &[u8], mtu: u16, id: u32) -> Result<Vec<Vec<u8>>> {
    let v4 = packet[0] >> 4 == 4;
    let header = if v4 { 20 } else { 40 };
    let overhead = if v4 { 20 } else { 48 };
    ensure!(
        usize::from(mtu) >= overhead + 8,
        "MTU too small for UDP fragments"
    );
    let chunk = (usize::from(mtu) - overhead) & !7;
    let body = &packet[header..];
    let mut result = Vec::with_capacity(body.len().div_ceil(chunk));
    for (index, bytes) in body.chunks(chunk).enumerate() {
        let offset = index * chunk;
        let more = offset + bytes.len() < body.len();
        let mut frag = Vec::with_capacity(overhead + bytes.len());
        if v4 {
            let mut h = etherparse::Ipv4Header::new(
                bytes.len() as u16,
                packet[8],
                etherparse::IpNumber::UDP,
                packet[12..16].try_into()?,
                packet[16..20].try_into()?,
            )?;
            h.dont_fragment = false;
            h.more_fragments = more;
            h.fragment_offset = etherparse::IpFragOffset::try_new((offset / 8) as u16)?;
            h.identification = id as u16;
            h.write(&mut frag)?;
        } else {
            let h = etherparse::Ipv6Header {
                payload_length: (bytes.len() + 8) as u16,
                next_header: etherparse::IpNumber::IPV6_FRAGMENTATION_HEADER,
                hop_limit: packet[7],
                source: packet[8..24].try_into()?,
                destination: packet[24..40].try_into()?,
                ..Default::default()
            };
            frag.extend(h.to_bytes());
            frag.extend([17, 0]);
            frag.extend(((offset as u16) | u16::from(more)).to_be_bytes());
            frag.extend(id.to_be_bytes());
        }
        frag.extend(bytes);
        result.push(frag);
    }
    Ok(result)
}
