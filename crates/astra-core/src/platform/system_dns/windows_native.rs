#![cfg(windows)]
//! Native Windows DNS read/write/flush helpers via iphlpapi.dll, advapi32.dll,
//! and dnsapi.dll, avoiding PowerShell and ipconfig process-spawn overhead.
use super::search::{WIN_BY_GUID, WIN_SERVERS_READ, WIN_SERVERS_SET, WIN_SET};
use anyhow::{bail, ensure, Context, Result};
use std::{
    io,
    ptr::{null, null_mut},
    sync::OnceLock,
};
use uuid::Uuid;
use windows_sys::core::GUID;
use windows_sys::Win32::{
    Foundation::{
        ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_NOT_SUPPORTED, ERROR_SUCCESS,
    },
    NetworkManagement::{
        IpHelper::{
            ConvertInterfaceAliasToLuid, ConvertInterfaceGuidToLuid, ConvertInterfaceLuidToGuid,
            FreeMibTable, GetIfTable2, DNS_INTERFACE_SETTINGS, DNS_INTERFACE_SETTINGS_VERSION1,
            DNS_SETTING_DOMAIN, DNS_SETTING_NAMESERVER, MIB_IF_TABLE2,
        },
        Ndis::NET_LUID_LH,
    },
    System::{
        LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW},
        Registry::{
            RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_LOCAL_MACHINE, KEY_READ,
            REG_EXPAND_SZ, REG_SZ,
        },
    },
};

const FILTER_INTERFACE_BIT: u8 = 0x02;

struct RegKey(HKEY);
impl Drop for RegKey {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { RegCloseKey(self.0) };
        }
    }
}

struct MibTable(*mut MIB_IF_TABLE2);
impl Drop for MibTable {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { FreeMibTable(self.0.cast()) };
        }
    }
}

fn wide(value: &str) -> Result<Vec<u16>> {
    ensure!(!value.contains('\0'), "NUL in Windows DNS parameter");
    Ok(value.encode_utf16().chain(Some(0)).collect())
}

fn uuid_to_guid(uuid: Uuid) -> GUID {
    GUID::from_u128(uuid.as_u128())
}

fn guid_to_uuid(guid: GUID) -> Uuid {
    Uuid::from_fields(guid.data1, guid.data2, guid.data3, &guid.data4)
}

fn utf16_z_to_string(slice: &[u16]) -> String {
    let end = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
    String::from_utf16_lossy(&slice[..end])
}

fn resolve_guid_by_alias(alias: &str) -> Result<Option<Uuid>> {
    let alias_w = wide(alias)?;
    let mut luid = NET_LUID_LH::default();
    if unsafe { ConvertInterfaceAliasToLuid(alias_w.as_ptr(), &mut luid) } == ERROR_SUCCESS {
        let mut guid = GUID::default();
        if unsafe { ConvertInterfaceLuidToGuid(&luid, &mut guid) } == ERROR_SUCCESS {
            return Ok(Some(guid_to_uuid(guid)));
        }
    }

    // Fallback to GetIfTable2 to locate hidden/disconnected adapters.
    let mut table_ptr = null_mut();
    let status = unsafe { GetIfTable2(&mut table_ptr) };
    if status != ERROR_SUCCESS {
        return Err(io::Error::from_raw_os_error(status as i32).into());
    }
    let table = MibTable(table_ptr);
    let rows = unsafe {
        std::slice::from_raw_parts((*table.0).Table.as_ptr(), (*table.0).NumEntries as usize)
    };
    let target = alias.to_lowercase();
    let mut matches = Vec::new();
    for row in rows {
        if row.InterfaceAndOperStatusFlags._bitfield & FILTER_INTERFACE_BIT != 0 {
            continue;
        }
        let row_alias = utf16_z_to_string(&row.Alias);
        if row_alias.to_lowercase() == target {
            let uuid = guid_to_uuid(row.InterfaceGuid);
            if !matches.contains(&uuid) {
                matches.push(uuid);
            }
        }
    }
    match matches.len() {
        0 => Ok(None),
        1 => Ok(Some(matches[0])),
        _ => bail!("Cannot identify DNS adapter"),
    }
}

fn resolve_guid_by_uuid(uuid: Uuid) -> Result<Option<Uuid>> {
    let guid = uuid_to_guid(uuid);
    let mut luid = NET_LUID_LH::default();
    if unsafe { ConvertInterfaceGuidToLuid(&guid, &mut luid) } == ERROR_SUCCESS {
        return Ok(Some(uuid));
    }

    let mut table_ptr = null_mut();
    let status = unsafe { GetIfTable2(&mut table_ptr) };
    if status != ERROR_SUCCESS {
        return Err(io::Error::from_raw_os_error(status as i32).into());
    }
    let table = MibTable(table_ptr);
    let rows = unsafe {
        std::slice::from_raw_parts((*table.0).Table.as_ptr(), (*table.0).NumEntries as usize)
    };
    for row in rows {
        if row.InterfaceAndOperStatusFlags._bitfield & FILTER_INTERFACE_BIT != 0 {
            continue;
        }
        if guid_to_uuid(row.InterfaceGuid) == uuid {
            return Ok(Some(uuid));
        }
    }
    Ok(None)
}

fn read_reg_string(key: HKEY, value_name: &str) -> Result<String> {
    let name_w = wide(value_name)?;
    let mut byte_len = 0u32;
    let mut reg_type = 0u32;
    let status = unsafe {
        RegQueryValueExW(
            key,
            name_w.as_ptr(),
            null(),
            &mut reg_type,
            null_mut(),
            &mut byte_len,
        )
    };
    if status == ERROR_FILE_NOT_FOUND {
        return Ok(String::new());
    }
    if status != ERROR_SUCCESS {
        return Err(io::Error::from_raw_os_error(status as i32).into());
    }
    if byte_len == 0 {
        return Ok(String::new());
    }

    let mut buffer = vec![0u16; (byte_len as usize).div_ceil(2)];
    loop {
        let mut actual_bytes = (buffer.len() * 2) as u32;
        let status = unsafe {
            RegQueryValueExW(
                key,
                name_w.as_ptr(),
                null(),
                &mut reg_type,
                buffer.as_mut_ptr().cast(),
                &mut actual_bytes,
            )
        };
        if status == ERROR_MORE_DATA {
            buffer.resize((actual_bytes as usize).div_ceil(2), 0);
            continue;
        }
        if status == ERROR_FILE_NOT_FOUND {
            return Ok(String::new());
        }
        if status != ERROR_SUCCESS {
            return Err(io::Error::from_raw_os_error(status as i32).into());
        }
        ensure!(
            reg_type == REG_SZ || reg_type == REG_EXPAND_SZ,
            "unexpected registry value type {reg_type} for {value_name}"
        );
        let words = (actual_bytes as usize) / 2;
        return Ok(utf16_z_to_string(&buffer[..words.min(buffer.len())]));
    }
}

fn read_interface_dns(uuid: Uuid) -> Result<String> {
    let braced = format!("{{{}}}", uuid.as_hyphenated());
    let subkey = format!(r"SYSTEM\CurrentControlSet\Services\Tcpip\Parameters\Interfaces\{braced}");
    let subkey_w = wide(&subkey)?;
    let mut hkey = null_mut();
    let status = unsafe {
        RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            subkey_w.as_ptr(),
            0,
            KEY_READ,
            &mut hkey,
        )
    };
    if status != ERROR_SUCCESS {
        return Err(io::Error::from_raw_os_error(status as i32))
            .with_context(|| format!("open Tcpip interface registry key {braced}"));
    }
    let key = RegKey(hkey);
    let name_server = read_reg_string(key.0, "NameServer")?;
    let domain = read_reg_string(key.0, "Domain")?;
    let servers: Vec<&str> = name_server
        .split(|c: char| matches!(c, ',' | ';') || c.is_whitespace())
        .filter(|s| !s.is_empty())
        .collect();
    Ok(serde_json::to_string(&(braced, servers, domain))?)
}

type SetInterfaceDnsSettingsFn =
    unsafe extern "system" fn(GUID, *const DNS_INTERFACE_SETTINGS) -> u32;
type DnsFlushResolverCacheFn = unsafe extern "system" fn() -> i32;

fn load_proc(dll: &str, symbol: &[u8]) -> Option<unsafe extern "system" fn() -> isize> {
    let dll_w = wide(dll).ok()?;
    let mut module = unsafe { GetModuleHandleW(dll_w.as_ptr()) };
    if module.is_null() {
        module = unsafe { LoadLibraryW(dll_w.as_ptr()) };
    }
    if module.is_null() {
        return None;
    }
    unsafe { GetProcAddress(module, symbol.as_ptr()) }
}

fn load_set_interface_dns_settings() -> Option<SetInterfaceDnsSettingsFn> {
    static FN: OnceLock<Option<SetInterfaceDnsSettingsFn>> = OnceLock::new();
    *FN.get_or_init(|| {
        let proc = load_proc("iphlpapi.dll", b"SetInterfaceDnsSettings\0")?;
        Some(unsafe { std::mem::transmute::<_, SetInterfaceDnsSettingsFn>(proc) })
    })
}

fn load_dns_flush_resolver_cache() -> Option<DnsFlushResolverCacheFn> {
    static FN: OnceLock<Option<DnsFlushResolverCacheFn>> = OnceLock::new();
    *FN.get_or_init(|| {
        let proc = load_proc("dnsapi.dll", b"DnsFlushResolverCache\0")?;
        Some(unsafe { std::mem::transmute::<_, DnsFlushResolverCacheFn>(proc) })
    })
}

fn set_interface_dns(
    uuid: Uuid,
    servers: Option<&str>,
    domain: Option<&str>,
) -> Option<Result<String>> {
    let set_fn = load_set_interface_dns_settings()?;
    let mut flags = 0u64;
    let mut servers_w = match servers.map(wide).transpose() {
        Ok(value) => value,
        Err(error) => return Some(Err(error)),
    };
    let mut domain_w = match domain.map(wide).transpose() {
        Ok(value) => value,
        Err(error) => return Some(Err(error)),
    };
    let mut settings = DNS_INTERFACE_SETTINGS {
        Version: DNS_INTERFACE_SETTINGS_VERSION1,
        ..Default::default()
    };
    if let Some(ref mut w) = servers_w {
        flags |= u64::from(DNS_SETTING_NAMESERVER);
        settings.NameServer = w.as_mut_ptr();
    }
    if let Some(ref mut w) = domain_w {
        flags |= u64::from(DNS_SETTING_DOMAIN);
        settings.Domain = w.as_mut_ptr();
    }
    settings.Flags = flags;
    let status = unsafe { set_fn(uuid_to_guid(uuid), &settings) };
    if status == ERROR_NOT_SUPPORTED {
        return None;
    }
    if status != ERROR_SUCCESS {
        return Some(Err(io::Error::from_raw_os_error(status as i32).into()));
    }
    Some(Ok(String::new()))
}

pub(super) fn try_run(argv: &[String]) -> Option<Result<String>> {
    let (op, rest) = argv.split_first()?;
    if !matches!(
        op.as_str(),
        WIN_SERVERS_READ | WIN_BY_GUID | WIN_SERVERS_SET | WIN_SET
    ) {
        return None;
    }
    let Some((identity, values)) = rest.split_first() else {
        return Some(Err(anyhow::anyhow!("missing adapter identity")));
    };
    match op.as_str() {
        WIN_SERVERS_READ => match resolve_guid_by_alias(identity) {
            Ok(Some(uuid)) => Some(read_interface_dns(uuid)),
            Ok(None) => Some(Ok("null".to_owned())),
            Err(error) => Some(Err(error)),
        },
        WIN_BY_GUID => {
            let uuid = match Uuid::parse_str(identity) {
                Ok(uuid) => uuid,
                Err(error) => return Some(Err(error.into())),
            };
            match resolve_guid_by_uuid(uuid) {
                Ok(Some(uuid)) => Some(read_interface_dns(uuid)),
                Ok(None) => Some(Ok("null".to_owned())),
                Err(error) => Some(Err(error)),
            }
        }
        WIN_SERVERS_SET => {
            let uuid = match Uuid::parse_str(identity) {
                Ok(uuid) => uuid,
                Err(error) => return Some(Err(error.into())),
            };
            let servers = values.join(",");
            set_interface_dns(uuid, Some(&servers), None)
        }
        WIN_SET => {
            if values.len() != 1 {
                return Some(Err(anyhow::anyhow!("unexpected Windows DNS operation")));
            }
            let uuid = match Uuid::parse_str(identity) {
                Ok(uuid) => uuid,
                Err(error) => return Some(Err(error.into())),
            };
            set_interface_dns(uuid, None, Some(&values[0]))
        }
        _ => None,
    }
}

pub(super) fn flush_native() -> bool {
    let Some(flush_fn) = load_dns_flush_resolver_cache() else {
        return false;
    };
    unsafe { flush_fn() != 0 }
}
