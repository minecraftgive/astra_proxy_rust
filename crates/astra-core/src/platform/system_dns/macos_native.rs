//! Native macOS `SCPreferences` DNS reader, batched writer, and parallel cache flush.
#![cfg(target_os = "macos")]

use anyhow::{bail, ensure, Context, Result};
use std::collections::HashMap;
use system_configuration::{
    core_foundation::{
        array::CFArray,
        base::{kCFAllocatorDefault, CFRelease, CFType, TCFType, ToVoid},
        boolean::CFBoolean,
        dictionary::{CFDictionary, CFDictionaryCreateMutableCopy, CFMutableDictionary},
        string::CFString,
    },
    network_configuration::{SCNetworkService, SCNetworkSet},
    preferences::SCPreferences,
    sys::{
        network_configuration::{
            SCNetworkProtocolGetConfiguration, SCNetworkProtocolRef,
            SCNetworkProtocolSetConfiguration, SCNetworkServiceAddProtocolType,
            SCNetworkServiceCopyProtocol, SCNetworkServiceGetEnabled, SCNetworkServiceGetName,
            SCNetworkSetCopyCurrent, SCNetworkSetCopyServices, SCNetworkSetGetServiceOrder,
        },
        preferences::{
            SCPreferencesApplyChanges, SCPreferencesCommitChanges, SCPreferencesGetValue,
            SCPreferencesLock, SCPreferencesUnlock,
        },
        schema_definitions::{
            kSCEntNetDNS, kSCPropNetDNSSearchDomains, kSCPropNetDNSServerAddresses,
            kSCPrefNetworkServices,
        },
    },
};

struct NetworkProtocol(SCNetworkProtocolRef);

impl Drop for NetworkProtocol {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { CFRelease(self.0.cast()) };
        }
    }
}

struct PrefsLock(SCPreferences);

impl Drop for PrefsLock {
    fn drop(&mut self) {
        unsafe {
            SCPreferencesUnlock(self.0.as_concrete_TypeRef());
        }
    }
}

fn dict_find(dict: &CFDictionary, key: &str) -> Option<CFType> {
    let key = CFString::new(key);
    let value = dict.find(key.as_concrete_TypeRef().to_void())?;
    Some(unsafe { CFType::wrap_under_get_rule(*value) })
}

fn is_hidden_service(network_services: Option<&CFDictionary>, id: &str) -> bool {
    let Some(all) = network_services else {
        return false;
    };
    let Some(svc_dict) = dict_find(all, id).and_then(|v| v.downcast_into::<CFDictionary>()) else {
        return false;
    };
    let Some(iface_dict) =
        dict_find(&svc_dict, "Interface").and_then(|v| v.downcast_into::<CFDictionary>())
    else {
        return false;
    };
    dict_find(&iface_dict, "HiddenConfiguration")
        .and_then(|v| v.downcast_into::<CFBoolean>())
        .is_some_and(bool::from)
}

fn current_set_services(prefs: &SCPreferences) -> Result<Vec<(SCNetworkService, String, bool)>> {
    let raw_set = unsafe { SCNetworkSetCopyCurrent(prefs.as_concrete_TypeRef()) };
    ensure!(!raw_set.is_null(), "no current macOS network location");
    let set = unsafe { SCNetworkSet::wrap_under_create_rule(raw_set) };
    let raw_services = unsafe { SCNetworkSetCopyServices(set.as_concrete_TypeRef()) };
    ensure!(
        !raw_services.is_null(),
        "current network location has no services"
    );
    let services = unsafe { CFArray::<SCNetworkService>::wrap_under_create_rule(raw_services) };

    let mut order = HashMap::new();
    let raw_order = unsafe { SCNetworkSetGetServiceOrder(set.as_concrete_TypeRef()) };
    if !raw_order.is_null() {
        let ids = unsafe { CFArray::<CFString>::wrap_under_get_rule(raw_order) };
        for (index, id) in ids.iter().enumerate() {
            order.insert(id.to_string(), index);
        }
    }

    let network_services = unsafe {
        let ptr = SCPreferencesGetValue(prefs.as_concrete_TypeRef(), kSCPrefNetworkServices);
        if ptr.is_null() {
            None
        } else {
            CFType::wrap_under_get_rule(ptr).downcast_into::<CFDictionary>()
        }
    };

    let mut entries = Vec::new();
    for service in &services {
        let Some(id) = service.id().map(|id| id.to_string()) else {
            continue;
        };
        if is_hidden_service(network_services.as_ref(), &id) {
            continue;
        }
        let name_ptr = unsafe { SCNetworkServiceGetName(service.as_concrete_TypeRef()) };
        if name_ptr.is_null() {
            continue;
        }
        let name = unsafe { CFString::wrap_under_get_rule(name_ptr) }.to_string();
        let enabled = unsafe { SCNetworkServiceGetEnabled(service.as_concrete_TypeRef()) } != 0;
        let rank = order.get(&id).copied().unwrap_or(usize::MAX);
        entries.push((rank, service.clone(), name, enabled));
    }
    entries.sort_by_key(|(rank, _, _, _)| *rank);
    Ok(entries
        .into_iter()
        .map(|(_, service, name, enabled)| (service, name, enabled))
        .collect())
}

fn find_service(prefs: &SCPreferences, name: &str) -> Result<SCNetworkService> {
    let mut matched = None;
    for (service, candidate, _) in current_set_services(prefs)? {
        if candidate == name {
            ensure!(matched.is_none(), "ambiguous macOS network service name");
            matched = Some(service);
        }
    }
    matched.with_context(|| format!("network service {name} is missing or renamed"))
}

fn dns_dict(service: &SCNetworkService) -> Option<CFDictionary> {
    let raw_proto =
        unsafe { SCNetworkServiceCopyProtocol(service.as_concrete_TypeRef(), kSCEntNetDNS) };
    if raw_proto.is_null() {
        return None;
    }
    let proto = NetworkProtocol(raw_proto);
    let raw_cfg = unsafe { SCNetworkProtocolGetConfiguration(proto.0) };
    if raw_cfg.is_null() {
        return None;
    }
    Some(unsafe { CFDictionary::wrap_under_get_rule(raw_cfg) })
}

fn read_dns_string_array(
    service: &str,
    key: system_configuration::sys::core_foundation_sys::string::CFStringRef,
    empty_label: &str,
) -> Result<String> {
    let prefs = SCPreferences::default(&CFString::new("Astra DNS takeover"));
    let svc = find_service(&prefs, service)?;
    let Some(dict) = dns_dict(&svc) else {
        return Ok(format!("There aren't any {empty_label} set on {service}."));
    };
    let Some(raw) = dict.find(key.to_void()) else {
        return Ok(format!("There aren't any {empty_label} set on {service}."));
    };
    let Some(array) = (unsafe { CFType::wrap_under_get_rule(*raw) }).downcast_into::<CFArray>()
    else {
        return Ok(format!("There aren't any {empty_label} set on {service}."));
    };
    let mut values = Vec::with_capacity(array.len() as usize);
    for item in &array {
        let text = unsafe { CFType::wrap_under_get_rule(*item) }
            .downcast_into::<CFString>()
            .with_context(|| format!("invalid {empty_label} entry on {service}"))?;
        values.push(text.to_string());
    }
    if values.is_empty() {
        Ok(format!("There aren't any {empty_label} set on {service}."))
    } else {
        Ok(values.join("\n"))
    }
}

/// Lists enabled macOS network services in the current `SCNetworkSet`.
pub(super) fn list_services() -> Result<Vec<String>> {
    let prefs = SCPreferences::default(&CFString::new("Astra DNS takeover"));
    Ok(current_set_services(&prefs)?
        .into_iter()
        .filter_map(|(_, name, enabled)| enabled.then_some(name))
        .collect())
}

/// Reads DNS servers for `service` in `networksetup -getdnsservers` format.
pub(super) fn read_dns_servers(service: &str) -> Result<String> {
    read_dns_string_array(
        service,
        unsafe { kSCPropNetDNSServerAddresses },
        "DNS Servers",
    )
}

/// Reads search domains for `service` in `networksetup -getsearchdomains` format.
pub(super) fn read_search_domains(service: &str) -> Result<String> {
    read_dns_string_array(
        service,
        unsafe { kSCPropNetDNSSearchDomains },
        "Search Domains",
    )
}

fn ensure_dns_protocol(service: &SCNetworkService) -> Result<NetworkProtocol> {
    let mut raw_proto =
        unsafe { SCNetworkServiceCopyProtocol(service.as_concrete_TypeRef(), kSCEntNetDNS) };
    if raw_proto.is_null() {
        let added =
            unsafe { SCNetworkServiceAddProtocolType(service.as_concrete_TypeRef(), kSCEntNetDNS) };
        ensure!(added != 0, "failed to add DNS protocol to macOS service");
        raw_proto =
            unsafe { SCNetworkServiceCopyProtocol(service.as_concrete_TypeRef(), kSCEntNetDNS) };
    }
    ensure!(!raw_proto.is_null(), "macOS service is missing DNS protocol");
    Ok(NetworkProtocol(raw_proto))
}

fn mutable_dns_dict(proto: &NetworkProtocol) -> Result<CFMutableDictionary<CFString, CFType>> {
    let raw_cfg = unsafe { SCNetworkProtocolGetConfiguration(proto.0) };
    if raw_cfg.is_null() {
        return Ok(CFMutableDictionary::new());
    }
    let mutable_ref = unsafe { CFDictionaryCreateMutableCopy(kCFAllocatorDefault, 0, raw_cfg) };
    ensure!(
        !mutable_ref.is_null(),
        "failed to copy macOS DNS dictionary"
    );
    Ok(unsafe { CFMutableDictionary::wrap_under_create_rule(mutable_ref) })
}

fn is_supported_dns_write(cmd: &[String]) -> bool {
    cmd.len() >= 4
        && cmd[0] == "/usr/sbin/networksetup"
        && matches!(cmd[1].as_str(), "-setdnsservers" | "-setsearchdomains")
}

/// Applies all `-setdnsservers` / `-setsearchdomains` updates in one
/// `SCPreferencesLock/Commit/Apply` transaction when running as root. Returns
/// `Ok(false)` if non-root, unsupported, or lock acquisition fails so the
/// caller falls back to `/usr/sbin/networksetup`.
pub(super) fn apply_batch(commands: &[Vec<String>]) -> Result<bool> {
    if commands.is_empty() {
        return Ok(true);
    }
    if unsafe { libc::geteuid() != 0 } {
        return Ok(false);
    }
    if !commands.iter().all(|cmd| is_supported_dns_write(cmd)) {
        return Ok(false);
    }
    let prefs = SCPreferences::default(&CFString::new("Astra DNS takeover"));
    if unsafe { SCPreferencesLock(prefs.as_concrete_TypeRef(), 1) } == 0 {
        return Ok(false);
    }
    let guard = PrefsLock(prefs);

    let mut per_service: HashMap<
        String,
        (NetworkProtocol, CFMutableDictionary<CFString, CFType>),
    > = HashMap::new();
    for cmd in commands {
        let service_name = &cmd[2];
        if !per_service.contains_key(service_name) {
            let service = find_service(&guard.0, service_name)?;
            let proto = ensure_dns_protocol(&service)?;
            let dict = mutable_dns_dict(&proto)?;
            per_service.insert(service_name.clone(), (proto, dict));
        }
        let (_, dict) = per_service.get_mut(service_name).expect("inserted above");
        let key = match cmd[1].as_str() {
            "-setdnsservers" => unsafe { CFString::wrap_under_get_rule(kSCPropNetDNSServerAddresses) },
            "-setsearchdomains" => unsafe { CFString::wrap_under_get_rule(kSCPropNetDNSSearchDomains) },
            _ => bail!("unsupported macOS DNS write command"),
        };
        let values = &cmd[3..];
        if values.len() == 1 && values[0].eq_ignore_ascii_case("Empty") {
            dict.remove(key);
        } else {
            let items: Vec<CFString> = values.iter().map(|v| CFString::new(v)).collect();
            let array = CFArray::from_CFTypes(&items);
            dict.set(key, array.as_CFType());
        }
    }

    for (proto, dict) in per_service.values() {
        let ok = unsafe { SCNetworkProtocolSetConfiguration(proto.0, dict.as_concrete_TypeRef()) };
        ensure!(ok != 0, "failed to store macOS DNS configuration");
    }
    ensure!(
        unsafe { SCPreferencesCommitChanges(guard.0.as_concrete_TypeRef()) } != 0,
        "failed to commit macOS DNS changes"
    );
    ensure!(
        unsafe { SCPreferencesApplyChanges(guard.0.as_concrete_TypeRef()) } != 0,
        "failed to apply macOS DNS changes"
    );
    drop(guard);
    Ok(true)
}

/// Flushes macOS DNS caches concurrently.
pub(super) fn flush_parallel() {
    std::thread::scope(|s| {
        s.spawn(|| {
            let _ = astra_platform::command::output(
                std::process::Command::new("dscacheutil").arg("-flushcache"),
            );
        });
        s.spawn(|| {
            let _ = astra_platform::command::output(
                std::process::Command::new("killall").args(["-HUP", "mDNSResponder"]),
            );
        });
    });
}
