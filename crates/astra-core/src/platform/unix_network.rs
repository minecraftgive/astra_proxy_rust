//! Physical default-route discovery and non-capturing direct subnet route table.
use super::egress::{DirectRouteTable, PhysicalEgress};
use anyhow::{ensure, Result};
#[cfg(any(target_os = "macos", target_os = "linux"))]
use std::collections::HashSet;
#[cfg(any(target_os = "macos", target_os = "linux"))]
use std::process::Command;

pub(super) fn inspect_egress_and_direct_routes(
    selected: Option<&str>,
    exclude: Option<&str>,
) -> (Result<PhysicalEgress>, DirectRouteTable) {
    let resolved_selected = match selected
        .map(astra_platform::egress_os::resolve_interface_name)
        .transpose()
    {
        Ok(value) => value,
        Err(error) => return (Err(error), DirectRouteTable::default()),
    };
    if let (Some(iface), Some(ex)) = (resolved_selected.as_deref(), exclude) {
        if iface == ex {
            return (
                Err(anyhow::anyhow!("TUN cannot be its own egress")),
                DirectRouteTable::default(),
            );
        }
    }
    let selected = resolved_selected.as_deref();

    #[cfg(target_os = "linux")]
    {
        let (v4_out, v6_out) = std::thread::scope(|s| {
            let v4 = s.spawn(|| {
                astra_platform::command::output(Command::new("ip").args(["-j", "-4", "route", "show"]))
            });
            let v6 = s.spawn(|| {
                astra_platform::command::output(Command::new("ip").args(["-j", "-6", "route", "show"]))
            });
            (v4.join(), v6.join())
        });
        let parse_family = |out: std::thread::Result<std::io::Result<std::process::Output>>| -> Result<Vec<serde_json::Value>> {
            let output = out.map_err(|_| anyhow::anyhow!("read physical routes panicked"))??;
            ensure!(output.status.success(), "read physical default routes failed");
            Ok(serde_json::from_slice(&output.stdout)?)
        };
        let rows_v4 = parse_family(v4_out);
        let rows_v6 = parse_family(v6_out);
        let direct = parse_linux_direct_routes(
            rows_v4.as_deref().unwrap_or(&[]),
            rows_v6.as_deref().unwrap_or(&[]),
            exclude,
        );
        let egress = (|| -> Result<PhysicalEgress> {
            let rows_v4 = rows_v4?;
            let rows_v6 = rows_v6?;
            let mut defaults = vec![];
            for (ipv6, rows) in [(false, &rows_v4), (true, &rows_v6)] {
                for row in rows {
                    if row["dst"].as_str() != Some("default") {
                        continue;
                    }
                    let Some(name) = row["dev"].as_str() else {
                        continue;
                    };
                    if name == "lo"
                        || exclude == Some(name)
                        || selected.is_some_and(|value| value != name)
                    {
                        continue;
                    }
                    let flags = row["flags"].as_array();
                    if flags.is_some_and(|flags| {
                        flags.iter().any(|flag| flag.as_str() == Some("linkdown"))
                    }) {
                        continue;
                    }
                    // Auto mode must not select an existing tunnel or virtual VPN.
                    if selected.is_none()
                        && !hardware_backed(&std::path::Path::new("/sys/class/net").join(name), 0)
                    {
                        continue;
                    }
                    defaults.push((
                        ipv6,
                        row["metric"].as_u64().unwrap_or(0),
                        name.to_owned(),
                        row["gateway"]
                            .as_str()
                            .and_then(|raw| raw.parse::<std::net::IpAddr>().ok()),
                    ));
                }
            }
            defaults.sort_by_key(|(ipv6, metric, _, _)| (*ipv6, *metric));
            let interface = match selected {
                Some(name) => name.to_owned(),
                None => defaults
                    .first()
                    .ok_or_else(|| {
                        anyhow::anyhow!(
                            "no active physical default route; configure egress.interface"
                        )
                    })?
                    .2
                    .clone(),
            };
            let mut result = PhysicalEgress {
                interface: interface.clone(),
                gateway: None,
                gateway6: None,
            };
            for (_, _, name, gateway) in defaults {
                if name == interface {
                    match gateway {
                        Some(std::net::IpAddr::V4(ip)) if result.gateway.is_none() => {
                            result.gateway = Some(ip)
                        }
                        Some(std::net::IpAddr::V6(ip)) if result.gateway6.is_none() => {
                            result.gateway6 = Some(ip)
                        }
                        _ => {}
                    }
                }
            }
            Ok(result)
        })();
        (egress, direct)
    }
    #[cfg(target_os = "macos")]
    {
        if let Ok(routes) = astra_platform::macos_routes::dump_routes() {
            let direct = parse_mac_direct_routes_sysctl(&routes, exclude);
            let egress = mac_egress_from_sysctl(&routes, selected, exclude);
            return (egress, direct);
        }
        let (inet, inet6) = std::thread::scope(|s| {
            let v4 = s.spawn(|| {
                astra_platform::command::output(
                    Command::new("/usr/sbin/netstat").args(["-rn", "-f", "inet"]),
                )
            });
            let v6 = s.spawn(|| {
                astra_platform::command::output(
                    Command::new("/usr/sbin/netstat").args(["-rn", "-f", "inet6"]),
                )
            });
            (v4.join(), v6.join())
        });
        let decode = |family: &str,
                      output: std::thread::Result<std::io::Result<std::process::Output>>|
         -> Result<String> {
            let output =
                output.map_err(|_| anyhow::anyhow!("read {family} default routes panicked"))??;
            ensure!(
                output.status.success(),
                "read {family} default routes failed"
            );
            Ok(String::from_utf8(output.stdout)?)
        };
        let v4_res = decode("inet", inet);
        let v6_res = decode("inet6", inet6);
        let direct = parse_mac_direct_routes(
            v4_res.as_deref().unwrap_or(""),
            v6_res.as_deref().unwrap_or(""),
            exclude,
        );
        let egress = (|| -> Result<PhysicalEgress> {
            let v4_table = v4_res?;
            let v6_table = v6_res?;
            let mut result = PhysicalEgress {
                interface: selected.unwrap_or_default().to_owned(),
                gateway: None,
                gateway6: None,
            };
            for table in [&v4_table, &v6_table] {
                let wanted = selected.or_else(|| {
                    (!result.interface.is_empty()).then_some(result.interface.as_str())
                });
                if let Some((interface, gateway)) = mac_default(table, wanted, exclude) {
                    result.interface = interface.to_owned();
                    match gateway {
                        Some(std::net::IpAddr::V4(ip)) => result.gateway = Some(ip),
                        Some(std::net::IpAddr::V6(ip)) => result.gateway6 = Some(ip),
                        None => {}
                    }
                }
            }
            ensure!(
                !result.interface.is_empty(),
                "no active default route for the physical egress; configure egress.interface"
            );
            Ok(result)
        })();
        (egress, direct)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = (selected, exclude);
        (
            Err(anyhow::anyhow!(
                "automatic egress discovery unsupported on this OS"
            )),
            DirectRouteTable::default(),
        )
    }
}

#[cfg(any(target_os = "linux", test))]
fn hardware_backed(link: &std::path::Path, depth: usize) -> bool {
    link.join("device").exists()
        || (depth < 8
            && std::fs::read_dir(link).is_ok_and(|entries| {
                entries.flatten().any(|entry| {
                    entry.file_name().as_encoded_bytes().starts_with(b"lower_")
                        && hardware_backed(&entry.path(), depth + 1)
                })
            }))
}

#[cfg(any(target_os = "linux", test))]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn parse_linux_direct_routes(
    v4_rows: &[serde_json::Value],
    v6_rows: &[serde_json::Value],
    exclude: Option<&str>,
) -> DirectRouteTable {
    let mut capturing: HashSet<String> = HashSet::new();
    if let Some(ex) = exclude {
        capturing.insert(ex.to_owned());
    }
    for row in v4_rows.iter().chain(v6_rows.iter()) {
        let Some(dev) = row["dev"].as_str() else { continue };
        let dst = row["dst"].as_str().unwrap_or("");
        if dev != "lo"
            && !hardware_backed(&std::path::Path::new("/sys/class/net").join(dev), 0)
            && (dst == "default"
                || dst
                    .parse::<ipnet::IpNet>()
                    .is_ok_and(|net| net.prefix_len() <= 1))
        {
            capturing.insert(dev.to_owned());
        }
    }
    let mut routes = Vec::new();
    for (ipv6, row) in v4_rows
        .iter()
        .map(|r| (false, r))
        .chain(v6_rows.iter().map(|r| (true, r)))
    {
        let Some(dev) = row["dev"].as_str() else { continue };
        if dev == "lo" || capturing.contains(dev) {
            continue;
        }
        let Some(dst) = row["dst"].as_str() else { continue };
        if dst == "default" {
            continue;
        }
        let Ok(net) = dst.parse::<ipnet::IpNet>() else {
            if let Ok(ip) = dst.parse::<std::net::IpAddr>() {
                let net = ipnet::IpNet::from(ip);
                if keep_direct_net(net, ipv6) {
                    routes.push((net, dev.to_owned()));
                }
            }
            continue;
        };
        if keep_direct_net(net, ipv6) {
            routes.push((net, dev.to_owned()));
        }
    }
    DirectRouteTable::from_routes(routes)
}

#[cfg(any(target_os = "macos", test))]
fn parse_macos_cidr(dest: &str, ipv6: bool) -> Option<ipnet::IpNet> {
    if dest == "default" {
        return None;
    }
    if ipv6 {
        let clean = dest.split('%').next()?;
        if let Ok(net) = clean.parse::<ipnet::IpNet>() {
            return Some(net.trunc());
        }
        if let Ok(ip) = clean.parse::<std::net::Ipv6Addr>() {
            return Some(ipnet::IpNet::from(std::net::IpAddr::V6(ip)));
        }
        return None;
    }
    let (raw_ip, raw_prefix) = match dest.split_once('/') {
        Some((ip, p)) => (ip, Some(p)),
        None => (dest, None),
    };
    let mut octets: Vec<u8> = raw_ip
        .split('.')
        .map(|part| part.parse::<u8>().ok())
        .collect::<Option<Vec<_>>>()?;
    if octets.is_empty() || octets.len() > 4 {
        return None;
    }
    let default_prefix = match (raw_prefix, octets.len()) {
        (Some(p), _) => p.parse::<u8>().ok()?,
        (None, 1) => 8,
        (None, 2) => 16,
        (None, 3) => 24,
        (None, _) => 32,
    };
    while octets.len() < 4 {
        octets.push(0);
    }
    let ip = std::net::Ipv4Addr::new(octets[0], octets[1], octets[2], octets[3]);
    ipnet::Ipv4Net::new(ip, default_prefix)
        .ok()
        .map(|n| ipnet::IpNet::V4(n.trunc()))
}

fn keep_direct_net(net: ipnet::IpNet, ipv6: bool) -> bool {
    let min_prefix = if ipv6 { 16 } else { 8 };
    if net.prefix_len() < min_prefix {
        return false;
    }
    let synthetic: ipnet::Ipv4Net = ipnet::Ipv4Net::new(std::net::Ipv4Addr::new(198, 18, 0, 0), 15).unwrap();
    match net.addr() {
        std::net::IpAddr::V4(ip) => {
            !ip.is_unspecified()
                && !ip.is_loopback()
                && !ip.is_link_local()
                && !ip.is_multicast()
                && !ip.is_broadcast()
                && !synthetic.contains(&ip)
        }
        std::net::IpAddr::V6(ip) => {
            !ip.is_unspecified()
                && !ip.is_loopback()
                && !ip.is_multicast()
                && (ip.segments()[0] & 0xffc0) != 0xfe80
        }
    }
}

#[cfg(any(target_os = "macos", test))]
fn parse_mac_direct_routes(
    v4_table: &str,
    v6_table: &str,
    exclude: Option<&str>,
) -> DirectRouteTable {
    let mut capturing: HashSet<String> = HashSet::new();
    if let Some(ex) = exclude {
        capturing.insert(ex.to_owned());
    }
    let parse_rows = |table: &str, ipv6: bool| -> Vec<(String, String, String, String)> {
        table
            .lines()
            .filter_map(|line| {
                let mut fields = line.split_whitespace();
                let dst = fields.next()?;
                let gw = fields.next()?;
                let flags = fields.next()?;
                let iface = fields.next()?;
                if !flags.contains('U') || flags.contains(['R', 'B', 'm']) {
                    return None;
                }
                if iface == "lo0"
                    || iface.starts_with("awdl")
                    || iface.starts_with("llw")
                    || iface.starts_with("anpi")
                    || iface.starts_with("gif")
                    || iface.starts_with("stf")
                {
                    return None;
                }
                let _ = ipv6;
                Some((
                    dst.to_owned(),
                    gw.to_owned(),
                    flags.to_owned(),
                    iface.to_owned(),
                ))
            })
            .collect()
    };
    let rows_v4 = parse_rows(v4_table, false);
    let rows_v6 = parse_rows(v6_table, true);
    for (ipv6, rows) in [(false, &rows_v4), (true, &rows_v6)] {
        for (dst, gw, flags, iface) in rows {
            if !(iface.starts_with("utun") || iface.starts_with("tun")) {
                continue;
            }
            let captures_default = (dst == "default" && !flags.contains('I'))
                || parse_macos_cidr(&dst, ipv6).is_some_and(|n| n.prefix_len() <= 1)
                || gw.starts_with("198.18.");
            if captures_default {
                capturing.insert(iface.clone());
            }
        }
    }
    let mut routes = Vec::new();
    for (ipv6, rows) in [(false, &rows_v4), (true, &rows_v6)] {
        for (dst, _, _, iface) in rows {
            if capturing.contains(iface) {
                continue;
            }
            let Some(net) = parse_macos_cidr(dst, ipv6) else {
                continue;
            };
            if keep_direct_net(net, ipv6) {
                routes.push((net, iface.clone()));
            }
        }
    }
    DirectRouteTable::from_routes(routes)
}

#[cfg(target_os = "macos")]
fn is_mac_ignored_direct_iface(iface: &str) -> bool {
    iface.is_empty()
        || iface == "lo0"
        || iface.starts_with("awdl")
        || iface.starts_with("llw")
        || iface.starts_with("anpi")
        || iface.starts_with("gif")
        || iface.starts_with("stf")
}

#[cfg(target_os = "macos")]
fn parse_mac_direct_routes_sysctl(
    routes: &[astra_platform::macos_routes::MacRoute],
    exclude: Option<&str>,
) -> DirectRouteTable {
    let mut capturing: HashSet<String> = HashSet::new();
    if let Some(ex) = exclude {
        capturing.insert(ex.to_owned());
    }
    let filtered: Vec<&astra_platform::macos_routes::MacRoute> = routes
        .iter()
        .filter(|route| {
            route.is_up()
                && !route.is_reject_or_blackhole()
                && !route.is_multicast()
                && !is_mac_ignored_direct_iface(&route.interface)
        })
        .collect();

    for route in &filtered {
        let iface = route.interface.as_str();
        if !(iface.starts_with("utun") || iface.starts_with("tun")) {
            continue;
        }
        let captures_default = (route.is_default() && !route.is_ifscope())
            || (!route.is_default() && route.prefix_len <= 1)
            || matches!(
                route.gateway_ip(),
                Some(std::net::IpAddr::V4(ip)) if ip.octets()[0] == 198 && ip.octets()[1] == 18
            );
        if captures_default {
            capturing.insert(iface.to_owned());
        }
    }

    let mut direct_routes = Vec::new();
    for route in filtered {
        if capturing.contains(&route.interface) || route.is_default() {
            continue;
        }
        let Ok(net) = ipnet::IpNet::new(route.destination, route.prefix_len) else {
            continue;
        };
        let net = net.trunc();
        if keep_direct_net(net, route.destination.is_ipv6()) {
            direct_routes.push((net, route.interface.clone()));
        }
    }
    DirectRouteTable::from_routes(direct_routes)
}

#[cfg(target_os = "macos")]
fn mac_egress_from_sysctl(
    routes: &[astra_platform::macos_routes::MacRoute],
    selected: Option<&str>,
    exclude: Option<&str>,
) -> Result<PhysicalEgress> {
    let mut result = PhysicalEgress {
        interface: selected.unwrap_or_default().to_owned(),
        gateway: None,
        gateway6: None,
    };
    for ipv6 in [false, true] {
        let wanted =
            selected.or_else(|| (!result.interface.is_empty()).then_some(result.interface.as_str()));
        let best = routes
            .iter()
            .filter(|route| {
                route.destination.is_ipv6() == ipv6
                    && route.is_default()
                    && route.is_up()
                    && !route.is_reject_or_blackhole()
                    && !route.interface.is_empty()
                    && route.interface != "lo0"
                    && exclude != Some(route.interface.as_str())
                    && wanted.is_none_or(|w| w == route.interface.as_str())
                    && (wanted.is_some() || !route.interface.starts_with("utun"))
            })
            .min_by_key(|route| route.is_ifscope());
        if let Some(route) = best {
            result.interface = route.interface.clone();
            match route.gateway_ip() {
                Some(std::net::IpAddr::V4(ip)) if !ipv6 => result.gateway = Some(ip),
                Some(std::net::IpAddr::V6(ip)) if ipv6 => result.gateway6 = Some(ip),
                _ => {}
            }
        }
    }
    ensure!(
        !result.interface.is_empty(),
        "no active default route for the physical egress; configure egress.interface"
    );
    Ok(result)
}

#[cfg(target_os = "macos")]
fn mac_default<'a>(
    table: &'a str,
    selected: Option<&str>,
    exclude: Option<&str>,
) -> Option<(&'a str, Option<std::net::IpAddr>)> {
    table
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            if fields.next()? != "default" {
                return None;
            }
            let gateway = fields.next()?;
            let flags = fields.next()?;
            let interface = fields.next()?;
            if !flags.contains('U')
                || flags.contains(['R', 'B'])
                || interface == "lo0"
                || exclude == Some(interface)
                || selected.is_some_and(|wanted| wanted != interface)
                || (selected.is_none() && interface.starts_with("utun"))
            {
                return None;
            }
            Some((
                flags.contains('I'),
                interface,
                gateway.split('%').next()?.parse().ok(),
            ))
        })
        .min_by_key(|(scoped, _, _)| *scoped)
        .map(|(_, interface, gateway)| (interface, gateway))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linux_logical_link_can_reach_hardware_through_lower_devices() {
        let root = std::env::temp_dir().join(format!("astra-netdev-{}", uuid::Uuid::new_v4()));
        let bridge = root.join("br0");
        let vlan = root.join("eth0.10");
        let nic = root.join("eth0");
        std::fs::create_dir_all(nic.join("device")).unwrap();
        std::fs::create_dir(&bridge).unwrap();
        std::fs::create_dir(&vlan).unwrap();
        std::os::unix::fs::symlink(&vlan, bridge.join("lower_eth0.10")).unwrap();
        std::os::unix::fs::symlink(&nic, vlan.join("lower_eth0")).unwrap();
        assert!(hardware_backed(&bridge, 0));
        assert!(!hardware_backed(&root, 0));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn mac_default_uses_underlying_route_and_keeps_gateway_on_selected_link() {
        let table = "default link#42 UCSg utun9\ndefault 10.0.0.1 UGScIg en7\ndefault 192.0.2.1 UGScg en0\n0/1 link#42 USc utun9";
        assert_eq!(
            mac_default(table, None, None),
            Some(("en0", Some("192.0.2.1".parse().unwrap())))
        );
        assert_eq!(mac_default(table, Some("en7"), None).unwrap().0, "en7");
        assert!(mac_default(table, Some("utun9"), Some("utun9")).is_none());
        let v6 = "default fe80::1%en7 UGcIg en7";
        assert_eq!(
            mac_default(v6, None, None),
            Some(("en7", Some("fe80::1".parse().unwrap())))
        );
        assert!(mac_default(v6, Some("en0"), None).is_none());
    }

    #[test]
    fn mac_direct_routes_keep_tailscale_vpn_and_exclude_capturing_tuns() {
        let v4 = "\
default            172.20.10.1        UGScg              en0
default            link#27            UCSg               utun9
default            link#18            UCSIg              utun2
1/8                198.18.0.1         UGSc               utun9
100.64/10          link#18            UCS                utun2
100.100.100.100    100.100.100.100    UH                 utun2
128.0/1            198.18.0.1         UGSc               utun9
172.20.10/28       link#12            UCS                en0
192.168.50/24      link#15            UCS                en4
";
        let routes = parse_mac_direct_routes(v4, "", None);
        assert_eq!(
            routes.lookup("100.89.84.100".parse().unwrap()),
            Some("utun2")
        );
        assert_eq!(
            routes.lookup("100.100.100.100".parse().unwrap()),
            Some("utun2")
        );
        assert_eq!(
            routes.lookup("192.168.50.10".parse().unwrap()),
            Some("en4")
        );
        // Capturing third-party proxy TUN utun9 must never capture direct traffic.
        assert_eq!(routes.lookup("1.1.1.1".parse().unwrap()), None);
        assert_eq!(routes.lookup("8.8.8.8".parse().unwrap()), None);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn mac_sysctl_egress_and_direct_routes_match_netstat_semantics() {
        use astra_platform::macos_routes::{
            MacRoute, MacRouteGateway, RTF_GATEWAY, RTF_HOST, RTF_IFSCOPE, RTF_UP,
        };
        let routes = vec![
            MacRoute {
                destination: "0.0.0.0".parse().unwrap(),
                prefix_len: 0,
                gateway: Some(MacRouteGateway::Ip {
                    addr: "172.20.10.1".parse().unwrap(),
                    scope_id: 0,
                }),
                interface: "en0".into(),
                interface_index: 12,
                flags: RTF_UP | RTF_GATEWAY,
            },
            MacRoute {
                destination: "0.0.0.0".parse().unwrap(),
                prefix_len: 0,
                gateway: Some(MacRouteGateway::Link {
                    index: 27,
                    addr: None,
                }),
                interface: "utun9".into(),
                interface_index: 27,
                flags: RTF_UP,
            },
            MacRoute {
                destination: "0.0.0.0".parse().unwrap(),
                prefix_len: 0,
                gateway: Some(MacRouteGateway::Link {
                    index: 18,
                    addr: None,
                }),
                interface: "utun2".into(),
                interface_index: 18,
                flags: RTF_UP | RTF_IFSCOPE,
            },
            MacRoute {
                destination: "1.0.0.0".parse().unwrap(),
                prefix_len: 8,
                gateway: Some(MacRouteGateway::Ip {
                    addr: "198.18.0.1".parse().unwrap(),
                    scope_id: 0,
                }),
                interface: "utun9".into(),
                interface_index: 27,
                flags: RTF_UP | RTF_GATEWAY,
            },
            MacRoute {
                destination: "100.64.0.0".parse().unwrap(),
                prefix_len: 10,
                gateway: Some(MacRouteGateway::Link {
                    index: 18,
                    addr: None,
                }),
                interface: "utun2".into(),
                interface_index: 18,
                flags: RTF_UP,
            },
            MacRoute {
                destination: "100.100.100.100".parse().unwrap(),
                prefix_len: 32,
                gateway: Some(MacRouteGateway::Ip {
                    addr: "100.100.100.100".parse().unwrap(),
                    scope_id: 0,
                }),
                interface: "utun2".into(),
                interface_index: 18,
                flags: RTF_UP | RTF_HOST,
            },
            MacRoute {
                destination: "192.168.50.0".parse().unwrap(),
                prefix_len: 24,
                gateway: Some(MacRouteGateway::Link {
                    index: 15,
                    addr: None,
                }),
                interface: "en4".into(),
                interface_index: 15,
                flags: RTF_UP,
            },
            MacRoute {
                destination: "::".parse().unwrap(),
                prefix_len: 0,
                gateway: Some(MacRouteGateway::Ip {
                    addr: "fe80::1".parse().unwrap(),
                    scope_id: 12,
                }),
                interface: "en0".into(),
                interface_index: 12,
                flags: RTF_UP | RTF_GATEWAY,
            },
        ];

        let egress = mac_egress_from_sysctl(&routes, None, None).unwrap();
        assert_eq!(egress.interface, "en0");
        assert_eq!(egress.gateway, Some("172.20.10.1".parse().unwrap()));
        assert_eq!(egress.gateway6, Some("fe80::1".parse().unwrap()));

        let direct = parse_mac_direct_routes_sysctl(&routes, None);
        assert_eq!(direct.lookup("100.89.84.100".parse().unwrap()), Some("utun2"));
        assert_eq!(direct.lookup("100.100.100.100".parse().unwrap()), Some("utun2"));
        assert_eq!(direct.lookup("192.168.50.10".parse().unwrap()), Some("en4"));
        assert_eq!(direct.lookup("1.1.1.1".parse().unwrap()), None);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn mac_sysctl_live_parity_with_netstat() {
        let sysctl_routes = astra_platform::macos_routes::dump_routes().unwrap();
        let sysctl_egress = mac_egress_from_sysctl(&sysctl_routes, None, None).ok();
        let sysctl_direct = parse_mac_direct_routes_sysctl(&sysctl_routes, None);

        let v4 = String::from_utf8(
            Command::new("/usr/sbin/netstat")
                .args(["-rn", "-f", "inet"])
                .output()
                .unwrap()
                .stdout,
        )
        .unwrap();
        let v6 = String::from_utf8(
            Command::new("/usr/sbin/netstat")
                .args(["-rn", "-f", "inet6"])
                .output()
                .unwrap()
                .stdout,
        )
        .unwrap();

        let mut netstat_egress = PhysicalEgress {
            interface: String::new(),
            gateway: None,
            gateway6: None,
        };
        for table in [&v4, &v6] {
            let wanted = (!netstat_egress.interface.is_empty())
                .then_some(netstat_egress.interface.as_str());
            if let Some((iface, gw)) = mac_default(table, wanted, None) {
                netstat_egress.interface = iface.to_owned();
                match gw {
                    Some(std::net::IpAddr::V4(ip)) => netstat_egress.gateway = Some(ip),
                    Some(std::net::IpAddr::V6(ip)) => netstat_egress.gateway6 = Some(ip),
                    None => {}
                }
            }
        }
        let expected_egress = (!netstat_egress.interface.is_empty()).then_some(netstat_egress);
        assert_eq!(sysctl_egress, expected_egress);

        let netstat_direct = parse_mac_direct_routes(&v4, &v6, None);
        assert_eq!(sysctl_direct, netstat_direct);
    }
}
