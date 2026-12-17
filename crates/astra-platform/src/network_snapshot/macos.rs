use super::*;

pub(super) async fn network() -> (Vec<Interface>, Vec<Route>, Vec<Issue>) {
    let (interfaces_and_hw, routes) = tokio::join!(
        tokio::task::spawn_blocking(|| {
            let interfaces = unix::interfaces();
            let physical: std::collections::HashSet<String> =
                crate::egress_os::macos_hardware_ports()
                    .into_iter()
                    .filter(|(_, port)| parsers::is_macos_physical_port(port))
                    .map(|(device, _)| device)
                    .collect();
            (interfaces, physical)
        }),
        command("/usr/sbin/netstat", &["-rn"])
    );
    let mut issues = vec![];
    let interfaces = match interfaces_and_hw {
        Ok((Ok(mut value), physical)) => {
            for interface in &mut value {
                if physical.contains(&interface.id) {
                    interface.kind = InterfaceKind::Physical;
                    interface.source = "getifaddrs + SystemConfiguration hardware port".into();
                }
            }
            value
        }
        Ok((Err(error), _)) => {
            issues.push(issue("interfaces", format!("{error:?}")));
            vec![]
        }
        Err(error) => {
            issues.push(issue("interfaces", format!("{error:?}")));
            vec![]
        }
    };
    let routes = match routes {
        Ok(text) => parsers::macos_routes(&text),
        Err(error) => {
            issues.push(issue("routes", error));
            vec![]
        }
    };
    (interfaces, routes, issues)
}
pub(super) async fn dns() -> (Vec<Resolver>, Vec<Issue>) {
    match command("/usr/sbin/scutil", &["--dns"]).await {
        Ok(text) => (parsers::scutil_dns(&text), vec![]),
        Err(error) => (vec![], vec![issue("dns", error)]),
    }
}
