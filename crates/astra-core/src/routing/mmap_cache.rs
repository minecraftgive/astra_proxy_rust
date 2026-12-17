//! Zero-copy `ASTRA_RULES_MMAP_V1` precompiled routing & GeoIP binary cache.
//!
//! Layout:
//! - 64-byte header:
//!   - `0..8`:   magic `b"ASTRMM01"`
//!   - `8..12`:  version `1u32` (LE)
//!   - `12..16`: flags `0u32` (LE)
//!   - `16..24`: total_len `u64` (LE)
//!   - `24..56`: SHA-256 digest of bytes `64..total_len`
//!   - `56..64`: directory_off `u64` (LE, = 64)
//! - Section directory (128 bytes at offset 64, all LE):
//!   - `arena_off: u64`, `arena_len: u64`
//!   - `exact_off: u64`, `exact_slots: u32`, `_pad: u32`
//!   - `suffix_off: u64`, `suffix_slots: u32`, `_pad: u32`
//!   - `subdomains_off: u64`, `subdomains_slots: u32`, `_pad: u32`
//!   - `v4_off: u64`, `v4_count: u32`, `_pad: u32`
//!   - `v6_off: u64`, `v6_count: u32`, `_pad: u32`
//!   - `geoip_v4_off: u64`, `geoip_v4_count: u32`, `_pad: u32`
//!   - `geoip_v6_off: u64`, `geoip_v6_count: u32`, `_pad: u32`
//!   - `meta_off: u64`, `meta_len: u64`
//! - Sections (zero-copy, unaligned-safe LE/BE reads):
//!   - UTF-8 domain arena
//!   - Open-addressing 16-byte `MmapDomainSlot` tables (`exact`, `suffix`, `subdomains`)
//!   - Sorted 16-byte IPv4 CIDR intervals `(start_le, end_le, index_le, action_le)`
//!   - Sorted 40-byte IPv6 CIDR intervals `(start_be[16], end_be[16], index_le, action_le)`
//!   - Sorted 8-byte GeoIP v4 intervals `(start_le, end_le)`
//!   - Sorted 32-byte GeoIP v6 intervals `(start_be[16], end_be[16])`
//!   - Compact JSON metadata tail (`sources`, `actions`, `default`, `direct_local`,
//!     `geoip`, `countries`, `keywords`, `regexes`, `patterns`, `process_name`,
//!     `process_path`, `port`, `network`, `v4_cidrs`, `v6_cidrs`, `min_*_idx`)

use anyhow::{bail, ensure, Context, Result};
use astra_model::config::routing::RoutingConfig;
use astra_model::RouteAction;
use astra_platform::mmap::ReadOnlyMmap;
use prost::{
    encoding::{decode_key, decode_varint, skip_field, DecodeContext, WireType},
    Message,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use super::data;
use super::engine::{Entry, RuleSource};
use super::resource::LoadPolicy;

const CACHE_KEY_TAG: &str = "ASTRA_RULES_MMAP_V1";
const MAGIC: &[u8; 8] = b"ASTRMM01";
const VERSION: u32 = 1;
const HEADER_LEN: usize = 64;
const DIRECTORY_LEN: usize = 144; // 9 entries * 16 bytes
const DOMAIN_SLOT_SIZE: usize = 16;
const V4_INTERVAL_SIZE: usize = 16;
const V6_INTERVAL_SIZE: usize = 40;
const GEOIP_V4_SIZE: usize = 8;
const GEOIP_V6_SIZE: usize = 32;
const MAX_CACHED_FILES: usize = 4;

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Zero-copy source for `maxminddb::Reader` backed by either an `mmap` or an owned `Vec<u8>`.
#[derive(Debug)]
pub(crate) enum MmapSource {
    Mapped(ReadOnlyMmap),
    Owned(Vec<u8>),
}

impl AsRef<[u8]> for MmapSource {
    #[inline]
    fn as_ref(&self) -> &[u8] {
        match self {
            Self::Mapped(m) => m.as_ref(),
            Self::Owned(v) => v.as_slice(),
        }
    }
}

/// Deterministic 64-bit hash (FNV-1a + splitmix64 avalanche) for open-addressing domain tables.
#[inline]
pub(crate) fn hash_domain(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    // splitmix64 finalizer for strong bit dispersion across both low mask bits and top 16-bit tag
    h ^= h >> 30;
    h = h.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    h ^= h >> 27;
    h = h.wrapping_mul(0x94d0_49bb_1331_11eb);
    h ^ (h >> 31)
}

#[inline]
fn hash_tag(hash: u64) -> u16 {
    (hash >> 48) as u16
}

#[inline]
fn read_u16_le(buf: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([buf[off], buf[off + 1]])
}

#[inline]
fn read_u32_le(buf: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
}

#[inline]
fn read_u64_le(buf: &[u8], off: usize) -> u64 {
    u64::from_le_bytes([
        buf[off],
        buf[off + 1],
        buf[off + 2],
        buf[off + 3],
        buf[off + 4],
        buf[off + 5],
        buf[off + 6],
        buf[off + 7],
    ])
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct MappedGeoipGroupMeta {
    pub(crate) code: String,
    pub(crate) entry_index: u32,
    pub(crate) entry_action: u32,
    pub(crate) inverse: bool,
    pub(crate) v4_start: u32,
    pub(crate) v4_len: u32,
    pub(crate) v6_start: u32,
    pub(crate) v6_len: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) enum CachedGeoipKind {
    None,
    Dat(Vec<MappedGeoipGroupMeta>),
    Mmdb(String),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct CachedSource {
    pub(crate) index: usize,
    pub(crate) end: usize,
    pub(crate) kind: String,
    pub(crate) value: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct CacheMetadata {
    pub(crate) sources: Vec<CachedSource>,
    pub(crate) actions: Vec<RouteAction>,
    pub(crate) default: RouteAction,
    pub(crate) direct_local: bool,
    pub(crate) geoip: CachedGeoipKind,
    pub(crate) countries: Vec<(String, u32, u32)>,
    pub(crate) keywords: Vec<(String, u32, u32)>,
    pub(crate) regexes: Vec<(String, u32, u32)>,
    pub(crate) patterns: Vec<(Vec<String>, u32, u32)>,
    pub(crate) process_name: Vec<(String, u32, u32)>,
    pub(crate) process_path: Vec<(String, u32, u32)>,
    pub(crate) port: Vec<(u16, u32, u32)>,
    pub(crate) network: Vec<(u8, u32, u32)>,
    pub(crate) v4_cidrs: Vec<(u32, u8, u32)>,
    pub(crate) v6_cidrs: Vec<(u64, u64, u8, u32)>,
    pub(crate) min_geoip_idx: u32,
    pub(crate) min_v4_idx: u32,
    pub(crate) min_v6_idx: u32,
    pub(crate) min_exact_idx: u32,
    pub(crate) min_suffix_idx: u32,
    pub(crate) min_regex_idx: u32,
    pub(crate) min_keyword_idx: u32,
    pub(crate) min_pattern_idx: u32,
}

/// Zero-copy view over a validated `ReadOnlyMmap` of an `ASTRA_RULES_MMAP_V1` cache file.
#[derive(Debug)]
pub(crate) struct MappedRuleTables {
    mmap: ReadOnlyMmap,
    arena_off: usize,
    arena_len: usize,
    exact_off: usize,
    exact_slots: usize,
    suffix_off: usize,
    suffix_slots: usize,
    subdomains_off: usize,
    subdomains_slots: usize,
    v4_off: usize,
    v4_count: usize,
    v6_off: usize,
    v6_count: usize,
    geoip_v4_off: usize,
    geoip_v4_count: usize,
    geoip_v6_off: usize,
    geoip_v6_count: usize,
    geoip_dat_groups: Vec<MappedGeoipGroupMeta>,
}

impl MappedRuleTables {
    /// Open and integrity-verify an `ASTRA_RULES_MMAP_V1` file, returning both the
    /// zero-copy table view and its decoded metadata tail.
    pub(crate) fn open(path: &Path) -> Result<(Arc<Self>, CacheMetadata)> {
        let mmap = ReadOnlyMmap::open(path)?;
        let bytes = mmap.as_slice();
        ensure!(
            bytes.len() >= HEADER_LEN + DIRECTORY_LEN,
            "mmap cache truncated (len={})",
            bytes.len()
        );
        ensure!(&bytes[0..8] == MAGIC, "mmap cache bad magic");
        let version = read_u32_le(bytes, 8);
        ensure!(version == VERSION, "unsupported mmap cache version {version}");
        let total_len = usize::try_from(read_u64_le(bytes, 16))
            .context("mmap cache total_len overflow")?;
        ensure!(
            total_len == bytes.len(),
            "mmap cache length mismatch: header={total_len}, actual={}",
            bytes.len()
        );
        let dir_off = usize::try_from(read_u64_le(bytes, 56))
            .context("mmap cache dir_off overflow")?;
        ensure!(dir_off == HEADER_LEN, "unexpected mmap cache directory offset {dir_off}");

        // Verify SHA-256 payload digest before trusting any offsets.
        let mut hasher = Sha256::new();
        hasher.update(&bytes[HEADER_LEN..]);
        let actual_digest = hasher.finalize();
        ensure!(
            actual_digest.as_slice() == &bytes[24..56],
            "mmap cache SHA-256 digest mismatch"
        );

        let d = &bytes[dir_off..dir_off + DIRECTORY_LEN];
        let arena_off = usize::try_from(read_u64_le(d, 0))?;
        let arena_len = usize::try_from(read_u64_le(d, 8))?;
        let exact_off = usize::try_from(read_u64_le(d, 16))?;
        let exact_slots = read_u32_le(d, 24) as usize;
        let suffix_off = usize::try_from(read_u64_le(d, 32))?;
        let suffix_slots = read_u32_le(d, 40) as usize;
        let subdomains_off = usize::try_from(read_u64_le(d, 48))?;
        let subdomains_slots = read_u32_le(d, 56) as usize;
        let v4_off = usize::try_from(read_u64_le(d, 64))?;
        let v4_count = read_u32_le(d, 72) as usize;
        let v6_off = usize::try_from(read_u64_le(d, 80))?;
        let v6_count = read_u32_le(d, 88) as usize;
        let geoip_v4_off = usize::try_from(read_u64_le(d, 96))?;
        let geoip_v4_count = read_u32_le(d, 104) as usize;
        let geoip_v6_off = usize::try_from(read_u64_le(d, 112))?;
        let geoip_v6_count = read_u32_le(d, 120) as usize;
        let meta_off = usize::try_from(read_u64_le(d, 128))?;
        let meta_len = usize::try_from(read_u64_le(d, 136))?;

        let check_range = |off: usize, len: usize, name: &str| -> Result<()> {
            let end = off
                .checked_add(len)
                .with_context(|| format!("mmap section {name} overflow"))?;
            ensure!(end <= bytes.len(), "mmap section {name} out of bounds");
            Ok(())
        };

        check_range(arena_off, arena_len, "arena")?;
        for (name, off, slots) in [
            ("exact", exact_off, exact_slots),
            ("suffix", suffix_off, suffix_slots),
            ("subdomains", subdomains_off, subdomains_slots),
        ] {
            ensure!(
                slots == 0 || slots.is_power_of_two(),
                "mmap section {name} slots must be 0 or power of 2"
            );
            let byte_len = slots
                .checked_mul(DOMAIN_SLOT_SIZE)
                .with_context(|| format!("mmap section {name} size overflow"))?;
            check_range(off, byte_len, name)?;
        }
        check_range(
            v4_off,
            v4_count
                .checked_mul(V4_INTERVAL_SIZE)
                .context("v4 size overflow")?,
            "v4",
        )?;
        check_range(
            v6_off,
            v6_count
                .checked_mul(V6_INTERVAL_SIZE)
                .context("v6 size overflow")?,
            "v6",
        )?;
        check_range(
            geoip_v4_off,
            geoip_v4_count
                .checked_mul(GEOIP_V4_SIZE)
                .context("geoip_v4 size overflow")?,
            "geoip_v4",
        )?;
        check_range(
            geoip_v6_off,
            geoip_v6_count
                .checked_mul(GEOIP_V6_SIZE)
                .context("geoip_v6 size overflow")?,
            "geoip_v6",
        )?;
        check_range(meta_off, meta_len, "metadata")?;

        let metadata: CacheMetadata =
            serde_json::from_slice(&bytes[meta_off..meta_off + meta_len])
                .context("decode mmap cache metadata")?;

        let geoip_dat_groups = match &metadata.geoip {
            CachedGeoipKind::Dat(groups) => {
                for g in groups {
                    let v4_end = (g.v4_start as usize)
                        .checked_add(g.v4_len as usize)
                        .context("geoip v4 group overflow")?;
                    ensure!(v4_end <= geoip_v4_count, "geoip v4 group out of bounds");
                    let v6_end = (g.v6_start as usize)
                        .checked_add(g.v6_len as usize)
                        .context("geoip v6 group overflow")?;
                    ensure!(v6_end <= geoip_v6_count, "geoip v6 group out of bounds");
                }
                groups.clone()
            }
            _ => Vec::new(),
        };

        let tables = Arc::new(Self {
            mmap,
            arena_off,
            arena_len,
            exact_off,
            exact_slots,
            suffix_off,
            suffix_slots,
            subdomains_off,
            subdomains_slots,
            v4_off,
            v4_count,
            v6_off,
            v6_count,
            geoip_v4_off,
            geoip_v4_count,
            geoip_v6_off,
            geoip_v6_count,
            geoip_dat_groups,
        });
        Ok((tables, metadata))
    }

    #[inline]
    fn arena(&self) -> &[u8] {
        &self.mmap.as_slice()[self.arena_off..self.arena_off + self.arena_len]
    }

    #[inline]
    fn probe_domain(&self, table_off: usize, slots: usize, key: &str) -> Option<Entry> {
        if slots == 0 {
            return None;
        }
        let key_bytes = key.as_bytes();
        let key_len = u16::try_from(key_bytes.len()).ok()?;
        let hash = hash_domain(key_bytes);
        let tag = hash_tag(hash);
        let mask = slots - 1;
        let bytes = self.mmap.as_slice();
        let arena = self.arena();
        let mut slot_idx = (hash as usize) & mask;

        for _ in 0..slots {
            let off = table_off + slot_idx * DOMAIN_SLOT_SIZE;
            let s_len = read_u16_le(bytes, off + 4);
            if s_len == 0 {
                return None;
            }
            if s_len == key_len && read_u16_le(bytes, off + 6) == tag {
                let s_off = read_u32_le(bytes, off) as usize;
                if let Some(candidate) = arena.get(s_off..s_off + s_len as usize) {
                    if candidate == key_bytes {
                        return Some(Entry {
                            index: read_u32_le(bytes, off + 8),
                            action: read_u32_le(bytes, off + 12),
                        });
                    }
                }
            }
            slot_idx = (slot_idx + 1) & mask;
        }
        None
    }

    #[inline]
    pub(crate) fn get_exact(&self, key: &str) -> Option<Entry> {
        self.probe_domain(self.exact_off, self.exact_slots, key)
    }

    #[inline]
    pub(crate) fn get_suffix(&self, key: &str) -> Option<Entry> {
        self.probe_domain(self.suffix_off, self.suffix_slots, key)
    }

    #[inline]
    pub(crate) fn get_subdomain(&self, key: &str) -> Option<Entry> {
        self.probe_domain(self.subdomains_off, self.subdomains_slots, key)
    }

    fn find_domain_in_table(
        &self,
        table_off: usize,
        slots: usize,
        target_index: u32,
    ) -> Option<String> {
        if slots == 0 {
            return None;
        }
        let bytes = self.mmap.as_slice();
        let arena = self.arena();
        for slot_idx in 0..slots {
            let off = table_off + slot_idx * DOMAIN_SLOT_SIZE;
            let s_len = read_u16_le(bytes, off + 4);
            if s_len == 0 {
                continue;
            }
            if read_u32_le(bytes, off + 8) == target_index {
                let s_off = read_u32_le(bytes, off) as usize;
                let slice = arena.get(s_off..s_off + s_len as usize)?;
                return std::str::from_utf8(slice).ok().map(str::to_owned);
            }
        }
        None
    }

    pub(crate) fn find_domain_by_index(&self, target_index: u32) -> Option<(String, String)> {
        if let Some(val) = self.find_domain_in_table(self.exact_off, self.exact_slots, target_index)
        {
            return Some(("domain_exact".into(), val));
        }
        if let Some(val) =
            self.find_domain_in_table(self.suffix_off, self.suffix_slots, target_index)
        {
            return Some(("domain_suffix".into(), val));
        }
        if let Some(val) =
            self.find_domain_in_table(self.subdomains_off, self.subdomains_slots, target_index)
        {
            return Some(("domain_subdomain".into(), val));
        }
        None
    }

    #[inline]
    pub(crate) fn lookup_v4(&self, ip: u32) -> Option<Entry> {
        if self.v4_count == 0 {
            return None;
        }
        let bytes = self.mmap.as_slice();
        let first_start = read_u32_le(bytes, self.v4_off);
        let last_off = self.v4_off + (self.v4_count - 1) * V4_INTERVAL_SIZE;
        let last_end = read_u32_le(bytes, last_off + 4);
        if ip < first_start || ip > last_end {
            return None;
        }
        let mut lo = 0usize;
        let mut hi = self.v4_count;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let start = read_u32_le(bytes, self.v4_off + mid * V4_INTERVAL_SIZE);
            if start <= ip {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        let off = self.v4_off + (lo - 1) * V4_INTERVAL_SIZE;
        let end = read_u32_le(bytes, off + 4);
        (ip <= end).then(|| Entry {
            index: read_u32_le(bytes, off + 8),
            action: read_u32_le(bytes, off + 12),
        })
    }

    #[inline]
    pub(crate) fn lookup_v6(&self, ip: u128) -> Option<Entry> {
        if self.v6_count == 0 {
            return None;
        }
        let needle = ip.to_be_bytes();
        let bytes = self.mmap.as_slice();
        let first_start = &bytes[self.v6_off..self.v6_off + 16];
        let last_off = self.v6_off + (self.v6_count - 1) * V6_INTERVAL_SIZE;
        let last_end = &bytes[last_off + 16..last_off + 32];
        if needle.as_slice() < first_start || needle.as_slice() > last_end {
            return None;
        }
        let mut lo = 0usize;
        let mut hi = self.v6_count;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let off = self.v6_off + mid * V6_INTERVAL_SIZE;
            if &bytes[off..off + 16] <= needle.as_slice() {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        let off = self.v6_off + (lo - 1) * V6_INTERVAL_SIZE;
        let end = &bytes[off + 16..off + 32];
        (needle.as_slice() <= end).then(|| Entry {
            index: read_u32_le(bytes, off + 32),
            action: read_u32_le(bytes, off + 36),
        })
    }

    #[inline]
    pub(crate) fn geoip_dat_groups(&self) -> &[MappedGeoipGroupMeta] {
        &self.geoip_dat_groups
    }

    #[inline]
    pub(crate) fn geoip_dat_matches(&self, group: &MappedGeoipGroupMeta, ip: IpAddr) -> bool {
        let found = match ip.to_canonical() {
            IpAddr::V4(v4) => self.geoip_v4_contains(group.v4_start as usize, group.v4_len as usize, u32::from(v4)),
            IpAddr::V6(v6) => self.geoip_v6_contains(group.v6_start as usize, group.v6_len as usize, u128::from(v6)),
        };
        found != group.inverse
    }

    #[inline]
    fn geoip_v4_contains(&self, start_idx: usize, len: usize, ip: u32) -> bool {
        if len == 0 || start_idx + len > self.geoip_v4_count {
            return false;
        }
        let bytes = self.mmap.as_slice();
        let base_off = self.geoip_v4_off + start_idx * GEOIP_V4_SIZE;
        let last_off = base_off + (len - 1) * GEOIP_V4_SIZE;
        let last_start = read_u32_le(bytes, last_off);
        if ip >= last_start {
            return ip <= read_u32_le(bytes, last_off + 4);
        }
        if ip < read_u32_le(bytes, base_off) {
            return false;
        }
        let mut lo = 0usize;
        let mut hi = len;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let start = read_u32_le(bytes, base_off + mid * GEOIP_V4_SIZE);
            if start <= ip {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        let off = base_off + (lo - 1) * GEOIP_V4_SIZE;
        ip <= read_u32_le(bytes, off + 4)
    }

    #[inline]
    fn geoip_v6_contains(&self, start_idx: usize, len: usize, ip: u128) -> bool {
        if len == 0 || start_idx + len > self.geoip_v6_count {
            return false;
        }
        let needle = ip.to_be_bytes();
        let bytes = self.mmap.as_slice();
        let base_off = self.geoip_v6_off + start_idx * GEOIP_V6_SIZE;
        let last_off = base_off + (len - 1) * GEOIP_V6_SIZE;
        if needle.as_slice() >= &bytes[last_off..last_off + 16] {
            return needle.as_slice() <= &bytes[last_off + 16..last_off + 32];
        }
        if needle.as_slice() < &bytes[base_off..base_off + 16] {
            return false;
        }
        let mut lo = 0usize;
        let mut hi = len;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let off = base_off + mid * GEOIP_V6_SIZE;
            if &bytes[off..off + 16] <= needle.as_slice() {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        let off = base_off + (lo - 1) * GEOIP_V6_SIZE;
        needle.as_slice() <= &bytes[off + 16..off + 32]
    }
}

/// Information about cacheability and key computation for a `(base, RoutingConfig, LoadPolicy)` tuple.
pub(crate) struct CacheProbe {
    pub(crate) key_hex24: String,
    pub(crate) allow_read: bool,
    pub(crate) served_stale: bool,
    pub(crate) geoip_effective_path: Option<PathBuf>,
}

fn canonical_path_for_stamp(path: &Path) -> PathBuf {
    std::fs::canonicalize(path)
        .unwrap_or_else(|_| std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf()))
}

type FileStamp = (u64, u64, u32);
type PatternBuckets = HashMap<usize, Vec<(Box<[Box<str>]>, Entry)>>;
type ExtractedGeoipRanges = (Vec<(u32, u32)>, Vec<(u128, u128)>, bool);

fn file_stamp(path: &Path) -> Option<FileStamp> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    let modified = meta.modified().ok()?;
    let dur = modified.duration_since(UNIX_EPOCH).unwrap_or_default();
    Some((meta.len(), dur.as_secs(), dur.subsec_nanos()))
}

fn effective_resource_path(base: &Path, raw: &str, url: Option<&str>) -> Result<(PathBuf, Option<PathBuf>)> {
    let source = data::resolve(base, raw);
    if url.is_some() {
        let runtime = astra_platform::storage::runtime_path(&source, "resources")?;
        if runtime.exists() {
            return Ok((runtime.clone(), Some(runtime)));
        }
        return Ok((source, Some(runtime)));
    }
    Ok((source, None))
}

fn is_fresh(path: &Path, interval: u64) -> bool {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
        .is_some_and(|age| age.as_secs() < interval)
}

/// Returns `true` when `config` benefits from the on-disk `.mmap` rule/geo cache
/// (any GeoIP/GeoSite database, external rule-set, or substantial inline rule list).
/// Trivial empty/tiny inline configs compile in microseconds and do not touch `<routing_dir>/.astra-cache`.
pub(crate) fn should_use_mmap_cache(config: &RoutingConfig) -> bool {
    config.geoip_database.is_some()
        || config.geosite_database.is_some()
        || config
            .rule_sets
            .values()
            .any(|rs| rs.enabled && (rs.path.is_some() || rs.url.is_some()))
        || config.rules.len() >= 64
}

/// Compute the deterministic content-addressed cache key and determine whether an
/// existing `.mmap` cache file may be read under `policy`.
pub(crate) fn probe_cache(
    base: &Path,
    config: &RoutingConfig,
    policy: LoadPolicy,
) -> Result<CacheProbe> {
    let mut allow_read = true;
    let mut served_stale = false;
    let mut stamps: Vec<(String, Option<FileStamp>)> = Vec::new();

    let mut add_resource = |raw: &str, url: Option<&str>, interval: u64| -> Result<PathBuf> {
        let (eff, runtime_path) = effective_resource_path(base, raw, url)?;
        let stamp = file_stamp(&eff);
        if let Some(runtime) = runtime_path {
            if stamp.is_none() {
                allow_read = false;
            } else {
                // Freshness matches `ResourceLoader::load_inner`: only the runtime
                // cache file (`runtime_path`) counts as fresh; an uncached local seed
                // is stale and must refresh on `LoadPolicy::Refresh`.
                let fresh = runtime.exists() && is_fresh(&runtime, interval);
                if !fresh {
                    match policy {
                        LoadPolicy::Refresh => allow_read = false,
                        LoadPolicy::PreferCache => served_stale = true,
                        LoadPolicy::ReadOnly => {}
                    }
                }
            }
        }
        let canon = canonical_path_for_stamp(&eff).to_string_lossy().into_owned();
        stamps.push((canon, stamp));
        Ok(eff)
    };

    for source in config.rule_sets.values() {
        if !source.enabled {
            continue;
        }
        if let Some(file) = &source.path {
            let _ = add_resource(file, source.url.as_deref(), source.interval)?;
        }
    }
    let geoip_effective_path = if let Some(file) = &config.geoip_database {
        Some(add_resource(
            file,
            config.geoip_url.as_deref(),
            config.geoip_interval,
        )?)
    } else {
        None
    };
    if let Some(file) = &config.geosite_database {
        let _ = add_resource(
            file,
            config.geosite_url.as_deref(),
            config.geosite_interval,
        )?;
    }

    stamps.sort_by(|a, b| a.0.cmp(&b.0));

    let mut hasher = Sha256::new();
    hasher.update(CACHE_KEY_TAG.as_bytes());
    hasher.update(b"\0");
    hasher.update(std::env::consts::ARCH.as_bytes());
    hasher.update(if cfg!(target_endian = "little") {
        b":le\0".as_slice()
    } else {
        b":be\0".as_slice()
    });
    // RoutingConfig uses BTreeMap for rule_sets and Vec for rules, so serde_json is deterministic.
    let canonical_cfg =
        serde_json::to_vec(config).context("serialize RoutingConfig for cache key")?;
    hasher.update((canonical_cfg.len() as u64).to_le_bytes());
    hasher.update(&canonical_cfg);

    hasher.update((stamps.len() as u64).to_le_bytes());
    for (canon, stamp) in &stamps {
        hasher.update((canon.len() as u64).to_le_bytes());
        hasher.update(canon.as_bytes());
        match stamp {
            Some((len, secs, nanos)) => {
                hasher.update([1u8]);
                hasher.update(len.to_le_bytes());
                hasher.update(secs.to_le_bytes());
                hasher.update(nanos.to_le_bytes());
            }
            None => {
                hasher.update([0u8]);
            }
        }
    }

    let digest = hasher.finalize();
    let mut hex24 = String::with_capacity(24);
    for byte in &digest[..12] {
        use std::fmt::Write as _;
        let _ = write!(&mut hex24, "{byte:02x}");
    }

    Ok(CacheProbe {
        key_hex24: hex24,
        allow_read,
        served_stale,
        geoip_effective_path,
    })
}

fn cache_filename(key_hex24: &str) -> String {
    format!("rules-{key_hex24}.mmap")
}

pub(crate) fn primary_cache_dir(base: &Path) -> PathBuf {
    base.join(".astra-cache")
}

pub(crate) fn fallback_cache_dir() -> PathBuf {
    std::env::temp_dir().join("astra-rules-cache")
}

/// Locate an existing `.mmap` cache file in the primary or fallback cache directory.
pub(crate) fn find_existing_cache_file(base: &Path, key_hex24: &str) -> Option<PathBuf> {
    let name = cache_filename(key_hex24);
    let primary = primary_cache_dir(base).join(&name);
    if primary.is_file() {
        return Some(primary);
    }
    let fallback = fallback_cache_dir().join(&name);
    if fallback.is_file() {
        return Some(fallback);
    }
    None
}

/// Selected GeoIP `.dat` ranges for serialization into the `.mmap` cache.
pub(crate) struct GeoipDatGroupRanges {
    pub(crate) code: String,
    pub(crate) entry: Entry,
    pub(crate) inverse: bool,
    pub(crate) v4: Vec<(u32, u32)>,
    pub(crate) v6: Vec<(u128, u128)>,
}

/// Input snapshot of an owned `RuleEngine` ready to be serialized into `ASTRA_RULES_MMAP_V1`.
pub(crate) struct CacheWriteInput<'a> {
    pub(crate) sources: &'a [RuleSource],
    pub(crate) actions: &'a [RouteAction],
    pub(crate) default: &'a RouteAction,
    pub(crate) direct_local: bool,
    pub(crate) exact: &'a HashMap<Box<str>, Entry>,
    pub(crate) suffix: &'a HashMap<Box<str>, Entry>,
    pub(crate) subdomains: &'a HashMap<Box<str>, Entry>,
    pub(crate) v4: &'a [(u32, u32, Entry)],
    pub(crate) v6: &'a [(u128, u128, Entry)],
    pub(crate) v4_cidrs: &'a [(u32, u8, u32)],
    pub(crate) v6_cidrs: &'a [(u128, u8, u32)],
    pub(crate) geoip_dat: Option<Vec<GeoipDatGroupRanges>>,
    pub(crate) geoip_mmdb_path: Option<String>,
    pub(crate) countries: &'a HashMap<Box<str>, Entry>,
    pub(crate) keywords: &'a [(Box<str>, Entry)],
    pub(crate) regexes: &'a [(Box<str>, Entry)],
    pub(crate) patterns: &'a PatternBuckets,
    pub(crate) process_name: &'a HashMap<Box<str>, Entry>,
    pub(crate) process_path: &'a HashMap<Box<str>, Entry>,
    pub(crate) port: &'a HashMap<u16, Entry>,
    pub(crate) network: &'a HashMap<u8, Entry>,
    pub(crate) min_geoip_idx: u32,
    pub(crate) min_v4_idx: u32,
    pub(crate) min_v6_idx: u32,
    pub(crate) min_exact_idx: u32,
    pub(crate) min_suffix_idx: u32,
    pub(crate) min_regex_idx: u32,
    pub(crate) min_keyword_idx: u32,
    pub(crate) min_pattern_idx: u32,
}

fn build_domain_table(
    entries: &HashMap<Box<str>, Entry>,
    arena: &mut Vec<u8>,
) -> Result<(Vec<u8>, u32)> {
    if entries.is_empty() {
        return Ok((Vec::new(), 0));
    }
    let slots = entries
        .len()
        .checked_mul(2)
        .context("domain table size overflow")?
        .next_power_of_two()
        .max(8);
    let slots_u32 = u32::try_from(slots).context("domain table exceeds u32 slots")?;
    let mask = slots - 1;
    let mut table = vec![0u8; slots * DOMAIN_SLOT_SIZE];

    // Sort by entry.index for deterministic cache bytes.
    let mut sorted: Vec<(&str, Entry)> = entries.iter().map(|(k, &v)| (k.as_ref(), v)).collect();
    sorted.sort_unstable_by_key(|(_, e)| e.index);

    for (key, entry) in sorted {
        let key_bytes = key.as_bytes();
        let str_len = u16::try_from(key_bytes.len()).context("domain exceeds u16 length")?;
        ensure!(str_len > 0, "empty domain key");
        let str_off = u32::try_from(arena.len()).context("domain arena exceeds 4 GiB")?;
        arena.extend_from_slice(key_bytes);

        let hash = hash_domain(key_bytes);
        let tag = hash_tag(hash);
        let mut idx = (hash as usize) & mask;
        loop {
            let off = idx * DOMAIN_SLOT_SIZE;
            if read_u16_le(&table, off + 4) == 0 {
                table[off..off + 4].copy_from_slice(&str_off.to_le_bytes());
                table[off + 4..off + 6].copy_from_slice(&str_len.to_le_bytes());
                table[off + 6..off + 8].copy_from_slice(&tag.to_le_bytes());
                table[off + 8..off + 12].copy_from_slice(&entry.index.to_le_bytes());
                table[off + 12..off + 16].copy_from_slice(&entry.action.to_le_bytes());
                break;
            }
            idx = (idx + 1) & mask;
        }
    }
    Ok((table, slots_u32))
}

/// Serialize `CacheWriteInput` into an `ASTRA_RULES_MMAP_V1` byte buffer.
pub(crate) fn encode_cache(input: &CacheWriteInput<'_>) -> Result<Vec<u8>> {
    let mut arena = Vec::new();
    let (exact_bytes, exact_slots) = build_domain_table(input.exact, &mut arena)?;
    let (suffix_bytes, suffix_slots) = build_domain_table(input.suffix, &mut arena)?;
    let (subdomains_bytes, subdomains_slots) = build_domain_table(input.subdomains, &mut arena)?;

    let mut v4_bytes = Vec::with_capacity(input.v4.len() * V4_INTERVAL_SIZE);
    for &(start, end, entry) in input.v4 {
        v4_bytes.extend_from_slice(&start.to_le_bytes());
        v4_bytes.extend_from_slice(&end.to_le_bytes());
        v4_bytes.extend_from_slice(&entry.index.to_le_bytes());
        v4_bytes.extend_from_slice(&entry.action.to_le_bytes());
    }

    let mut v6_bytes = Vec::with_capacity(input.v6.len() * V6_INTERVAL_SIZE);
    for &(start, end, entry) in input.v6 {
        v6_bytes.extend_from_slice(&start.to_be_bytes());
        v6_bytes.extend_from_slice(&end.to_be_bytes());
        v6_bytes.extend_from_slice(&entry.index.to_le_bytes());
        v6_bytes.extend_from_slice(&entry.action.to_le_bytes());
    }

    let mut geoip_v4_bytes = Vec::new();
    let mut geoip_v6_bytes = Vec::new();
    let mut geoip_v4_count: u32 = 0;
    let mut geoip_v6_count: u32 = 0;

    let geoip_kind = if let Some(groups) = &input.geoip_dat {
        let mut metas = Vec::with_capacity(groups.len());
        for g in groups {
            let v4_start = geoip_v4_count;
            let v4_len = u32::try_from(g.v4.len()).context("geoip v4 count overflow")?;
            for &(s, e) in &g.v4 {
                geoip_v4_bytes.extend_from_slice(&s.to_le_bytes());
                geoip_v4_bytes.extend_from_slice(&e.to_le_bytes());
            }
            geoip_v4_count = geoip_v4_count
                .checked_add(v4_len)
                .context("geoip v4 total overflow")?;

            let v6_start = geoip_v6_count;
            let v6_len = u32::try_from(g.v6.len()).context("geoip v6 count overflow")?;
            for &(s, e) in &g.v6 {
                geoip_v6_bytes.extend_from_slice(&s.to_be_bytes());
                geoip_v6_bytes.extend_from_slice(&e.to_be_bytes());
            }
            geoip_v6_count = geoip_v6_count
                .checked_add(v6_len)
                .context("geoip v6 total overflow")?;

            metas.push(MappedGeoipGroupMeta {
                code: g.code.clone(),
                entry_index: g.entry.index,
                entry_action: g.entry.action,
                inverse: g.inverse,
                v4_start,
                v4_len,
                v6_start,
                v6_len,
            });
        }
        CachedGeoipKind::Dat(metas)
    } else if let Some(path) = &input.geoip_mmdb_path {
        CachedGeoipKind::Mmdb(path.clone())
    } else {
        CachedGeoipKind::None
    };

    let mut countries: Vec<(String, u32, u32)> = input
        .countries
        .iter()
        .map(|(k, e)| (k.to_string(), e.index, e.action))
        .collect();
    countries.sort_unstable_by_key(|(_, idx, _)| *idx);

    let mut patterns: Vec<(Vec<String>, u32, u32)> = input
        .patterns
        .values()
        .flat_map(|list| {
            list.iter().map(|(labels, e)| {
                (
                    labels.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
                    e.index,
                    e.action,
                )
            })
        })
        .collect();
    patterns.sort_unstable_by_key(|(_, idx, _)| *idx);

    let mut process_name: Vec<(String, u32, u32)> = input
        .process_name
        .iter()
        .map(|(k, e)| (k.to_string(), e.index, e.action))
        .collect();
    process_name.sort_unstable_by_key(|(_, idx, _)| *idx);

    let mut process_path: Vec<(String, u32, u32)> = input
        .process_path
        .iter()
        .map(|(k, e)| (k.to_string(), e.index, e.action))
        .collect();
    process_path.sort_unstable_by_key(|(_, idx, _)| *idx);

    let mut port: Vec<(u16, u32, u32)> = input
        .port
        .iter()
        .map(|(&k, e)| (k, e.index, e.action))
        .collect();
    port.sort_unstable_by_key(|(_, idx, _)| *idx);

    let mut network: Vec<(u8, u32, u32)> = input
        .network
        .iter()
        .map(|(&k, e)| (k, e.index, e.action))
        .collect();
    network.sort_unstable_by_key(|(_, idx, _)| *idx);

    let metadata = CacheMetadata {
        sources: input
            .sources
            .iter()
            .map(|s| CachedSource {
                index: s.index(),
                end: s.end(),
                kind: s.kind().to_owned(),
                value: s.value().to_owned(),
            })
            .collect(),
        actions: input.actions.to_vec(),
        default: input.default.clone(),
        direct_local: input.direct_local,
        geoip: geoip_kind,
        countries,
        keywords: input
            .keywords
            .iter()
            .map(|(k, e)| (k.to_string(), e.index, e.action))
            .collect(),
        regexes: input
            .regexes
            .iter()
            .map(|(k, e)| (k.to_string(), e.index, e.action))
            .collect(),
        patterns,
        process_name,
        process_path,
        port,
        network,
        v4_cidrs: input.v4_cidrs.to_vec(),
        v6_cidrs: input
            .v6_cidrs
            .iter()
            .map(|&(ip, bits, idx)| ((ip >> 64) as u64, ip as u64, bits, idx))
            .collect(),
        min_geoip_idx: input.min_geoip_idx,
        min_v4_idx: input.min_v4_idx,
        min_v6_idx: input.min_v6_idx,
        min_exact_idx: input.min_exact_idx,
        min_suffix_idx: input.min_suffix_idx,
        min_regex_idx: input.min_regex_idx,
        min_keyword_idx: input.min_keyword_idx,
        min_pattern_idx: input.min_pattern_idx,
    };
    let meta_bytes = serde_json::to_vec(&metadata).context("encode mmap cache metadata")?;

    let mut cursor = HEADER_LEN + DIRECTORY_LEN;
    let align8 = |pos: usize| (pos + 7) & !7;

    let arena_off = cursor;
    cursor = align8(cursor + arena.len());
    let exact_off = cursor;
    cursor = align8(cursor + exact_bytes.len());
    let suffix_off = cursor;
    cursor = align8(cursor + suffix_bytes.len());
    let subdomains_off = cursor;
    cursor = align8(cursor + subdomains_bytes.len());
    let v4_off = cursor;
    cursor = align8(cursor + v4_bytes.len());
    let v6_off = cursor;
    cursor = align8(cursor + v6_bytes.len());
    let geoip_v4_off = cursor;
    cursor = align8(cursor + geoip_v4_bytes.len());
    let geoip_v6_off = cursor;
    cursor = align8(cursor + geoip_v6_bytes.len());
    let meta_off = cursor;
    let total_len = meta_off + meta_bytes.len();

    let mut out = vec![0u8; total_len];

    // Write directory
    let d = &mut out[HEADER_LEN..HEADER_LEN + DIRECTORY_LEN];
    d[0..8].copy_from_slice(&(arena_off as u64).to_le_bytes());
    d[8..16].copy_from_slice(&(arena.len() as u64).to_le_bytes());
    d[16..24].copy_from_slice(&(exact_off as u64).to_le_bytes());
    d[24..28].copy_from_slice(&exact_slots.to_le_bytes());
    d[32..40].copy_from_slice(&(suffix_off as u64).to_le_bytes());
    d[40..44].copy_from_slice(&suffix_slots.to_le_bytes());
    d[48..56].copy_from_slice(&(subdomains_off as u64).to_le_bytes());
    d[56..60].copy_from_slice(&subdomains_slots.to_le_bytes());
    d[64..72].copy_from_slice(&(v4_off as u64).to_le_bytes());
    d[72..76].copy_from_slice(&(u32::try_from(input.v4.len())?).to_le_bytes());
    d[80..88].copy_from_slice(&(v6_off as u64).to_le_bytes());
    d[88..92].copy_from_slice(&(u32::try_from(input.v6.len())?).to_le_bytes());
    d[96..104].copy_from_slice(&(geoip_v4_off as u64).to_le_bytes());
    d[104..108].copy_from_slice(&geoip_v4_count.to_le_bytes());
    d[112..120].copy_from_slice(&(geoip_v6_off as u64).to_le_bytes());
    d[120..124].copy_from_slice(&geoip_v6_count.to_le_bytes());
    d[128..136].copy_from_slice(&(meta_off as u64).to_le_bytes());
    d[136..144].copy_from_slice(&(meta_bytes.len() as u64).to_le_bytes());

    // Copy sections
    out[arena_off..arena_off + arena.len()].copy_from_slice(&arena);
    out[exact_off..exact_off + exact_bytes.len()].copy_from_slice(&exact_bytes);
    out[suffix_off..suffix_off + suffix_bytes.len()].copy_from_slice(&suffix_bytes);
    out[subdomains_off..subdomains_off + subdomains_bytes.len()]
        .copy_from_slice(&subdomains_bytes);
    out[v4_off..v4_off + v4_bytes.len()].copy_from_slice(&v4_bytes);
    out[v6_off..v6_off + v6_bytes.len()].copy_from_slice(&v6_bytes);
    out[geoip_v4_off..geoip_v4_off + geoip_v4_bytes.len()].copy_from_slice(&geoip_v4_bytes);
    out[geoip_v6_off..geoip_v6_off + geoip_v6_bytes.len()].copy_from_slice(&geoip_v6_bytes);
    out[meta_off..meta_off + meta_bytes.len()].copy_from_slice(&meta_bytes);

    // Hash payload and write 64-byte header
    let mut hasher = Sha256::new();
    hasher.update(&out[HEADER_LEN..]);
    let digest = hasher.finalize();

    out[0..8].copy_from_slice(MAGIC);
    out[8..12].copy_from_slice(&VERSION.to_le_bytes());
    out[12..16].copy_from_slice(&0u32.to_le_bytes());
    out[16..24].copy_from_slice(&(total_len as u64).to_le_bytes());
    out[24..56].copy_from_slice(&digest);
    out[56..64].copy_from_slice(&(HEADER_LEN as u64).to_le_bytes());

    Ok(out)
}

fn write_atomic_in_dir(dir: &Path, key_hex24: &str, bytes: &[u8]) -> Result<PathBuf> {
    std::fs::create_dir_all(dir)
        .with_context(|| format!("create mmap cache dir {}", dir.display()))?;
    let final_path = dir.join(cache_filename(key_hex24));
    let nonce = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_path = dir.join(format!(
        ".rules-{key_hex24}-{}-{nonce}.tmp",
        std::process::id()
    ));
    let write_res = (|| -> Result<()> {
        let mut file = std::fs::File::create(&tmp_path)
            .with_context(|| format!("create temp mmap cache {}", tmp_path.display()))?;
        file.write_all(bytes)?;
        file.sync_all()?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(err);
    }
    if let Err(err) = std::fs::rename(&tmp_path, &final_path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(err).with_context(|| {
            format!(
                "rename mmap cache {} -> {}",
                tmp_path.display(),
                final_path.display()
            )
        });
    }
    prune_old_caches(dir, &final_path);
    Ok(final_path)
}

fn prune_old_caches(dir: &Path, keep: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<(SystemTime, PathBuf)> = entries
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let path = e.path();
            let name = path.file_name()?.to_str()?;
            if !name.starts_with("rules-") || !name.ends_with(".mmap") {
                return None;
            }
            let modified = e.metadata().ok()?.modified().unwrap_or(UNIX_EPOCH);
            Some((modified, path))
        })
        .collect();
    if files.len() <= MAX_CACHED_FILES {
        return;
    }
    files.sort_by_key(|a| std::cmp::Reverse(a.0));
    let mut kept = 0usize;
    for (_, path) in files {
        if path == keep || kept < MAX_CACHED_FILES {
            kept += 1;
        } else {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Atomically persist the encoded cache to `<base>/.astra-cache/rules-<sha24>.mmap`,
/// falling back to `temp_dir()/astra-rules-cache/` if `<base>` is read-only.
pub(crate) fn save_cache_bytes(base: &Path, key_hex24: &str, bytes: &[u8]) -> Result<PathBuf> {
    let primary = primary_cache_dir(base);
    match write_atomic_in_dir(&primary, key_hex24, bytes) {
        Ok(path) => Ok(path),
        Err(primary_err) => {
            let fallback = fallback_cache_dir();
            write_atomic_in_dir(&fallback, key_hex24, bytes).with_context(|| {
                format!(
                    "write mmap cache to primary ({primary_err:#}) and fallback {}",
                    fallback.display()
                )
            })
        }
    }
}

// --- Selected GeoIP .dat interval extraction (cold-compile cache builder only) ---

#[derive(Clone, PartialEq, Message)]
struct GeoipGroupMeta {
    #[prost(string, tag = "1")]
    country_code: String,
    #[prost(bool, tag = "3")]
    inverse_match: bool,
}

fn visit_messages(
    mut bytes: &[u8],
    field: u32,
    mut visit: impl FnMut(&[u8]) -> Result<()>,
) -> Result<()> {
    while !bytes.is_empty() {
        let (tag, wire) = decode_key(&mut bytes)?;
        if tag == field {
            ensure!(
                wire == WireType::LengthDelimited,
                "invalid GEOIP message wire type"
            );
            let len = decode_varint(&mut bytes)?;
            ensure!(len <= bytes.len() as u64, "truncated GEOIP message");
            let (message, rest) = bytes.split_at(len as usize);
            visit(message)?;
            bytes = rest;
        } else {
            skip_field(wire, tag, &mut bytes, DecodeContext::default())?;
        }
    }
    Ok(())
}

fn mask4(bits: u8) -> u32 {
    if bits == 0 {
        0
    } else {
        u32::MAX << (32 - bits)
    }
}

fn mask6(bits: u8) -> u128 {
    if bits == 0 {
        0
    } else {
        u128::MAX << (128 - bits)
    }
}

fn merge_ranges<T: Copy + Ord>(mut ranges: Vec<(T, T)>, next: impl Fn(T) -> T) -> Vec<(T, T)> {
    ranges.sort_unstable();
    let mut merged: Vec<(T, T)> = Vec::with_capacity(ranges.len());
    for (start, end) in ranges {
        if let Some(last) = merged.last_mut() {
            if start <= next(last.1) {
                last.1 = last.1.max(end);
                continue;
            }
        }
        merged.push((start, end));
    }
    merged
}

/// Extract merged IPv4/IPv6 ranges for selected `geoip.dat` countries in `countries_dat` order.
pub(crate) fn extract_geoip_dat_ranges(
    path: &Path,
    countries_dat: &[(Box<str>, Entry)],
) -> Result<Vec<GeoipDatGroupRanges>> {
    let bytes = std::fs::read(path)
        .with_context(|| format!("read geoip.dat for mmap cache {}", path.display()))?;
    let selected: HashSet<&str> = countries_dat.iter().map(|(c, _)| c.as_ref()).collect();
    let mut extracted: HashMap<String, ExtractedGeoipRanges> =
        HashMap::with_capacity(selected.len());
    let mut cidr = data::geoip::Cidr::default();

    visit_messages(&bytes, 1, |msg| {
        let meta = GeoipGroupMeta::decode(msg)?;
        let key = data::geoip::category(&meta.country_code)?;
        if !selected.contains(key.as_str()) {
            return Ok(());
        }
        let mut v4 = Vec::new();
        let mut v6 = Vec::new();
        visit_messages(msg, 2, |cidr_bytes| {
            cidr.clear();
            cidr.merge(cidr_bytes)?;
            match cidr.ip.len() {
                4 => {
                    ensure!(cidr.prefix <= 32, "invalid IPv4 prefix in GEOIP {key}");
                    let ip = Ipv4Addr::from(<[u8; 4]>::try_from(cidr.ip.as_slice())?);
                    let bits = cidr.prefix as u8;
                    let start = u32::from(ip) & mask4(bits);
                    v4.push((start, start | !mask4(bits)));
                }
                16 => {
                    ensure!(cidr.prefix <= 128, "invalid IPv6 prefix in GEOIP {key}");
                    let ip = Ipv6Addr::from(<[u8; 16]>::try_from(cidr.ip.as_slice())?);
                    let bits = cidr.prefix as u8;
                    let start = u128::from(ip) & mask6(bits);
                    v6.push((start, start | !mask6(bits)));
                }
                _ => bail!("invalid IP bytes in GEOIP {key}"),
            }
            Ok(())
        })?;
        extracted.insert(
            key,
            (
                merge_ranges(v4, |end| end.saturating_add(1)),
                merge_ranges(v6, |end| end.saturating_add(1)),
                meta.inverse_match,
            ),
        );
        Ok(())
    })?;

    let mut out = Vec::with_capacity(countries_dat.len());
    for (code, entry) in countries_dat {
        let (v4, v6, inverse) = extracted
            .remove(code.as_ref())
            .with_context(|| format!("GEOIP category not found in dat: {code}"))?;
        out.push(GeoipDatGroupRanges {
            code: code.to_string(),
            entry: *entry,
            inverse,
            v4,
            v6,
        });
    }
    Ok(out)
}
