use super::*;

pub(super) async fn network() -> (Vec<Interface>, Vec<Route>, Vec<Issue>) {
    let sampled = tokio::task::spawn_blocking(|| {
        let interfaces = unix::interfaces();
        let physical: std::collections::HashSet<String> =
            crate::egress_os::macos_hardware_ports()
                .into_iter()
                .filter(|(_, port)| parsers::is_macos_physical_port(port))
                .map(|(device, _)| device)
                .collect();
        let routes = crate::macos_routes::dump_routes().map(|rows| {
            let iface_map = crate::macos_routes::interface_name_map().ok();
            rows.into_iter()
                .map(|route| {
                    let destination = route.destination_display();
                    let gateway = route.gateway_display(iface_map.as_ref());
                    let flags = vec![route.netstat_flags()];
                    let interface_id = (!route.interface.is_empty()).then_some(route.interface);
                    Route {
                        destination,
                        gateway,
                        interface_id,
                        flags,
                        source: "sysctl NET_RT_DUMP".into(),
                    }
                })
                .collect::<Vec<_>>()
        });
        (interfaces, physical, routes)
    })
    .await;
    let mut issues = vec![];
    let (interfaces, sysctl_routes) = match sampled {
        Ok((Ok(mut value), physical, routes)) => {
            for interface in &mut value {
                if physical.contains(&interface.id) {
                    interface.kind = InterfaceKind::Physical;
                    interface.source = "getifaddrs + SystemConfiguration hardware port".into();
                }
            }
            (value, Some(routes))
        }
        Ok((Err(error), _, routes)) => {
            issues.push(issue("interfaces", format!("{error:?}")));
            (vec![], Some(routes))
        }
        Err(error) => {
            issues.push(issue("interfaces", format!("{error:?}")));
            (vec![], None)
        }
    };
    let routes = match sysctl_routes {
        Some(Ok(rows)) => rows,
        _ => match command("/usr/sbin/netstat", &["-rn"]).await {
            Ok(text) => parsers::macos_routes(&text),
            Err(error) => {
                issues.push(issue("routes", error));
                vec![]
            }
        },
    };
    (interfaces, routes, issues)
}
pub(super) async fn dns() -> (Vec<Resolver>, Vec<Issue>) {
    match command("/usr/sbin/scutil", &["--dns"]).await {
        Ok(text) => (parsers::scutil_dns(&text), vec![]),
        Err(error) => (vec![], vec![issue("dns", error)]),
    }
}
