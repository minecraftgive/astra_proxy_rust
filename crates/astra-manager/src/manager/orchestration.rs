//! Profile inspection, connection lifecycle orchestration, port conflict remedies, health checks, and safe fixes.
use super::*;
use astra_ipc::management::v2::{
    ErrorCode, FileScope, HealthCheckItem, HealthReport, HealthSeverity, InboundTakeover,
    PortConflict, ProfileInspection, Remedy, SaveOutcome, StartOutcome,
};
use std::net::{IpAddr, SocketAddr, TcpListener};

fn parse_listeners_from_config(text: &str) -> Vec<(String, String, Option<SocketAddr>)> {
    let Ok(val) = toml::from_str::<toml::Value>(text) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for key in ["socks5_listen", "http_listen", "mixed_listen"] {
        if let Some(raw) = val.get(key).and_then(toml::Value::as_str) {
            let addr = raw.parse::<SocketAddr>().ok();
            out.push((key.to_owned(), raw.to_owned(), addr));
        }
    }
    out
}

fn find_free_port(ip: IpAddr, occupied_port: u16, avoid: &[u16]) -> Option<u16> {
    for delta in 1u16..=200 {
        let Some(candidate) = occupied_port.checked_add(delta) else {
            break;
        };
        if candidate == 0 || avoid.contains(&candidate) {
            continue;
        }
        if TcpListener::bind(SocketAddr::new(ip, candidate)).is_ok() {
            return Some(candidate);
        }
    }
    TcpListener::bind(SocketAddr::new(ip, 0))
        .ok()
        .and_then(|listener| listener.local_addr().ok())
        .map(|addr| addr.port())
        .filter(|p| !avoid.contains(p))
}

fn inspect_port_occupant(port: u16) -> (Option<String>, Option<u32>) {
    #[cfg(unix)]
    {
        let Ok(output) = std::process::Command::new("lsof")
            .args(["-nP", &format!("-iTCP:{port}"), "-sTCP:LISTEN", "-F", "pc"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .output()
        else {
            return (None, None);
        };
        if !output.status.success() {
            return (None, None);
        }
        let text = String::from_utf8_lossy(&output.stdout);
        let mut pid = None;
        let mut name = None;
        for line in text.lines() {
            if let Some(rest) = line.strip_prefix('p') {
                if pid.is_none() {
                    pid = rest.parse::<u32>().ok();
                }
            } else if let Some(rest) = line.strip_prefix('c') {
                if name.is_none() && !rest.is_empty() {
                    name = Some(rest.to_owned());
                }
            }
        }
        (name, pid)
    }
    #[cfg(not(unix))]
    {
        let _ = port;
        (None, None)
    }
}

fn is_port_free(addr: SocketAddr) -> bool {
    if addr.port() == 0 {
        return true;
    }
    TcpListener::bind(addr).is_ok()
}

fn process_is_elevated() -> bool {
    #[cfg(unix)]
    {
        unsafe { libc::geteuid() == 0 }
    }
    #[cfg(windows)]
    {
        astra_platform::elevation::is_elevated().unwrap_or(false)
    }
}

fn dns_server_is_plaintext(addr: &str) -> bool {
    let trimmed = addr.trim();
    if trimmed.starts_with("https://") || trimmed.starts_with("tls://") || trimmed.starts_with("dot://") {
        return false;
    }
    // Any bare IP/host or udp:// or tcp:// DNS upstream is plaintext on the wire.
    true
}

impl Manager {
    fn running_ports_for(&self, exclude_instance: Option<&str>) -> Vec<u16> {
        let mut ports = Vec::new();
        for (name, run) in &self.running {
            if exclude_instance == Some(name.as_str()) {
                continue;
            }
            for (_, _, addr) in parse_listeners_from_config(&run.config) {
                if let Some(addr) = addr {
                    if addr.port() > 0 && !ports.contains(&addr.port()) {
                        ports.push(addr.port());
                    }
                }
            }
        }
        ports
    }

    fn collect_port_conflicts(
        &self,
        instance_name: &str,
        config_text: &str,
        handoff_ports: &[u16],
    ) -> Vec<PortConflict> {
        let self_running = self.running.contains_key(instance_name);
        if self_running {
            return Vec::new();
        }
        let listeners = parse_listeners_from_config(config_text);
        let mut used_ports: Vec<u16> = listeners
            .iter()
            .filter_map(|(_, _, addr)| addr.map(|a| a.port()))
            .collect();
        let mut conflicts = Vec::new();
        for (listener, _raw, addr) in listeners {
            let Some(addr) = addr else {
                continue;
            };
            if addr.port() == 0 || handoff_ports.contains(&addr.port()) {
                continue;
            }
            if !is_port_free(addr) {
                let (occupant_name, occupant_pid) = inspect_port_occupant(addr.port());
                let suggested_port = find_free_port(addr.ip(), addr.port(), &used_ports);
                if let Some(p) = suggested_port {
                    used_ports.push(p);
                }
                conflicts.push(PortConflict {
                    port: addr.port(),
                    listener,
                    occupant_name,
                    occupant_pid,
                    suggested_port,
                });
            }
        }
        conflicts
    }

    fn stale_session_pid(&self, name: &str) -> Option<u32> {
        let path = self.home.join("processes").join(format!("{name}.json"));
        let bytes = astra_platform::storage::read_bounded(&path, 64 * 1024).ok()?;
        let value: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
        value
            .get("identity")
            .and_then(|id| id.get("process"))
            .and_then(|p| p.get("pid"))
            .and_then(|v| v.as_u64())
            .and_then(|v| u32::try_from(v).ok())
    }

    fn has_stale_session(&self, name: &str) -> bool {
        if self.blocked.contains_key(name) {
            return true;
        }
        if self.running.contains_key(name) {
            return false;
        }
        let socket = self.socket(name);
        if socket.exists() {
            return astra_platform::platform::recover_stale_endpoint(&socket)
                .map(|recovered| !recovered && socket.exists())
                .unwrap_or(true);
        }
        false
    }

    fn needs_tun_elevation(&self, name: &str, takeover: InboundTakeover) -> bool {
        if !takeover.tun {
            return false;
        }
        if process_is_elevated() {
            return false;
        }
        #[cfg(windows)]
        if Self::elevation_service_installed().unwrap_or(false) {
            return false;
        }
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if self
            .running
            .get(name)
            .is_some_and(|run| matches!(run.child, ManagedChild::Adopted(_)))
        {
            return false;
        }
        let _ = name;
        true
    }

    fn sync_overrides_to_disk(
        &self,
        config_path: &Path,
        takeover: InboundTakeover,
    ) -> Result<()> {
        let mut overrides =
            astra_platform::runtime::load_overrides_in(&self.runtime_dir, config_path)
                .unwrap_or_default();
        overrides.system_proxy = Some(takeover.system_proxy);
        overrides.tun = Some(takeover.tun);
        overrides.allow_lan = Some(takeover.allow_lan);
        let path =
            astra_platform::storage::runtime_path_in(&self.runtime_dir, config_path, "overrides")?;
        if let Some(parent) = path.parent() {
            private_dir(parent)?;
        }
        astra_platform::storage::write_json(&path, &overrides)?;
        Ok(())
    }

    pub(crate) fn inspect_profile(&self, name: &str) -> Result<ProfileInspection> {
        let instance = self.registered_instance(name)?;
        let stored = self.state.instance(name)?;
        let raw_text = match read_config(&instance.config) {
            Ok(text) => text,
            Err(err) => {
                return Ok(ProfileInspection {
                    instance: name.to_owned(),
                    config_path: instance.config,
                    valid: false,
                    validation_error: Some(format!("{err:#}")),
                    limit_bytes: CONFIG_LIMIT,
                    inbound_takeover: stored.inbound_takeover,
                    ..Default::default()
                });
            }
        };
        let config_bytes = raw_text.len();
        let effective = match read_effective_config(&instance.config) {
            Ok(text) => text,
            Err(err) => {
                return Ok(ProfileInspection {
                    instance: name.to_owned(),
                    config_path: instance.config,
                    valid: false,
                    validation_error: Some(format!("{err:#}")),
                    config_bytes,
                    limit_bytes: CONFIG_LIMIT,
                    inbound_takeover: stored.inbound_takeover,
                    ..Default::default()
                });
            }
        };

        let mut valid = config_bytes <= CONFIG_LIMIT;
        let mut validation_error = (!valid).then(|| "Configuration exceeds 480 KiB".to_owned());
        if valid {
            if let Err(err) =
                nodes::validate_merged_bundle_in_memory(&instance.config, &effective, None)
            {
                valid = false;
                validation_error = Some(format!("{err:#}"));
            }
        }

        let parsed_listeners = parse_listeners_from_config(&effective);
        let listeners: Vec<String> = parsed_listeners
            .iter()
            .map(|(k, v, _)| format!("{k} {v}"))
            .collect();
        let ports: Vec<u16> = parsed_listeners
            .iter()
            .filter_map(|(_, _, addr)| addr.map(|a| a.port()).filter(|&p| p > 0))
            .collect();

        let other_running_ports = self.running_ports_for(Some(name));
        let handoff_ports: Vec<u16> = ports
            .iter()
            .copied()
            .filter(|p| other_running_ports.contains(p))
            .collect();
        let port_conflicts = self.collect_port_conflicts(name, &effective, &handoff_ports);

        let parsed_cfg = toml::from_str::<astra_model::config::proxy::ProxyConfig>(&effective).ok();
        let auto_start = parsed_cfg.as_ref().is_some_and(|c| c.auto_start);
        let tun_configured =
            stored.inbound_takeover.tun || parsed_cfg.as_ref().is_some_and(|c| c.tun.is_some());
        let requires_elevation = tun_configured && !process_is_elevated();

        let node_count =
            nodes::collect_outbound_tags_best_effort(&instance.config, &effective, None).len();
        let group_count =
            nodes::collect_proxy_groups_best_effort(&instance.config, &effective, None).len();
        let routing_path = astra_model::config::routing::routing_path_for(&instance.config);
        let rule_count = read_config(&routing_path)
            .ok()
            .and_then(|rt| {
                toml::from_str::<astra_model::config::routing::RoutingConfig>(&rt).ok()
            })
            .map_or(0, |rc| rc.rules.len());

        Ok(ProfileInspection {
            instance: name.to_owned(),
            config_path: instance.config,
            valid,
            validation_error,
            config_bytes,
            limit_bytes: CONFIG_LIMIT,
            listeners,
            ports,
            handoff_ports,
            port_conflicts,
            requires_elevation,
            inbound_takeover: stored.inbound_takeover,
            group_count,
            node_count,
            rule_count,
            auto_start,
        })
    }

    pub(crate) async fn connect_profile(
        &mut self,
        name: &str,
        takeover: Option<InboundTakeover>,
        force: bool,
    ) -> Result<StartOutcome> {
        let instance = self.registered_instance(name)?;
        let effective_takeover = match takeover {
            Some(t) => {
                self.state.set_instance_inbound_takeover(name, t)?;
                t
            }
            None => self.state.instance(name)?.inbound_takeover,
        };
        self.sync_overrides_to_disk(&instance.config, effective_takeover)?;

        if !self.running.contains_key(name) {
            if self.has_stale_session(name) && !force {
                let stale_pid = self.stale_session_pid(name);
                return Err(crate::error::with_remedy(
                    ErrorCode::Conflict,
                    format!("Stale session detected for {name}; confirm ForceTakeover to replace"),
                    Remedy::ForceTakeover {
                        instance: name.to_owned(),
                        stale_pid,
                    },
                ));
            }
            if let Ok(effective) = read_effective_config(&instance.config) {
                let conflicts = self.collect_port_conflicts(name, &effective, &[]);
                if let Some(conflict) = conflicts.into_iter().next() {
                    if let Some(suggested_port) = conflict.suggested_port {
                        return Err(crate::error::with_remedy(
                            ErrorCode::Conflict,
                            format!(
                                "Listener {} port {} is occupied",
                                conflict.listener, conflict.port
                            ),
                            Remedy::ReallocatePort {
                                instance: name.to_owned(),
                                listener: conflict.listener,
                                occupied_port: conflict.port,
                                suggested_port,
                                occupant_name: conflict.occupant_name,
                                occupant_pid: conflict.occupant_pid,
                            },
                        ));
                    }
                }
            }
        }

        if self.needs_tun_elevation(name, effective_takeover) {
            return Err(crate::error::with_remedy(
                ErrorCode::RequiresLocalAction,
                format!("TUN mode for {name} requires local administrator elevation"),
                Remedy::ElevateTun {
                    instance: name.to_owned(),
                },
            ));
        }

        let outcome = if self.running.contains_key(name) {
            StartOutcome::Started {
                message: "Already connected".into(),
            }
        } else if force {
            let warnings = self.start_with_recovery(name, true).await?;
            StartOutcome::Started {
                message: format!("Connected{warnings}"),
            }
        } else {
            self.execute_start(name.to_owned()).await?
        };

        if self.running.contains_key(name) {
            let socket = self.socket(name);
            let _ = control::runtime(
                &socket,
                astra_model::runtime::Command::SetModes {
                    system_proxy: Some(effective_takeover.system_proxy),
                    tun: Some(effective_takeover.tun),
                },
            )
            .await;
            let _ = control::runtime(
                &socket,
                astra_model::runtime::Command::AllowLan(effective_takeover.allow_lan),
            )
            .await;
        }

        self.state.set_active_profile(Some(name))?;
        self.notify();
        Ok(outcome)
    }

    pub(crate) async fn disconnect_profile(&mut self, name: &str) -> Result<String> {
        self.registered_instance(name)?;
        if self.running.contains_key(name) {
            let socket = self.socket(name);
            let _ = control::runtime(
                &socket,
                astra_model::runtime::Command::SetModes {
                    system_proxy: Some(false),
                    tun: Some(false),
                },
            )
            .await;
            self.stop(name).await?;
        }
        Ok(format!("Disconnected {name}"))
    }

    pub(crate) async fn activate_profile(
        &mut self,
        name: &str,
        force: bool,
    ) -> Result<StartOutcome> {
        let instance = self.registered_instance(name)?;
        let effective = read_effective_config(&instance.config)?;
        nodes::validate_merged_bundle_in_memory(&instance.config, &effective, None)
            .map_err(|err| crate::error::message(ErrorCode::InvalidRequest, format!("{err:#}")))?;

        if !self.running.contains_key(name) {
            if self.has_stale_session(name) && !force {
                let stale_pid = self.stale_session_pid(name);
                return Err(crate::error::with_remedy(
                    ErrorCode::Conflict,
                    format!("Stale session detected for {name}; confirm ForceTakeover to replace"),
                    Remedy::ForceTakeover {
                        instance: name.to_owned(),
                        stale_pid,
                    },
                ));
            }
            let handoff_ports = self.running_ports_for(Some(name));
            let conflicts = self.collect_port_conflicts(name, &effective, &handoff_ports);
            if let Some(conflict) = conflicts.into_iter().next() {
                if let Some(suggested_port) = conflict.suggested_port {
                    return Err(crate::error::with_remedy(
                        ErrorCode::Conflict,
                        format!(
                            "Listener {} port {} is occupied",
                            conflict.listener, conflict.port
                        ),
                        Remedy::ReallocatePort {
                            instance: name.to_owned(),
                            listener: conflict.listener,
                            occupied_port: conflict.port,
                            suggested_port,
                            occupant_name: conflict.occupant_name,
                            occupant_pid: conflict.occupant_pid,
                        },
                    ));
                }
            }
        }

        // Stop any other running profile(s) atomically to hand over system proxy / TUN / ports.
        let others: Vec<String> = self
            .running
            .keys()
            .filter(|k| k.as_str() != name)
            .cloned()
            .collect();
        for other in others {
            let _ = control::runtime(
                &self.socket(&other),
                astra_model::runtime::Command::SetModes {
                    system_proxy: Some(false),
                    tun: Some(false),
                },
            )
            .await;
            self.stop(&other).await?;
        }

        let takeover = self.state.instance(name)?.inbound_takeover;
        self.state.set_active_profile(Some(name))?;
        self.connect_profile(name, Some(takeover), force).await
    }

    pub(crate) async fn set_auto_start(&mut self, name: &str, enabled: bool) -> Result<String> {
        let instance = self.instance(name)?;
        let original = read_config(&instance.config)?;
        let mut doc = original
            .parse::<toml_edit::DocumentMut>()
            .map_err(|err| crate::error::message(ErrorCode::InvalidRequest, err.to_string()))?;
        doc.insert("auto_start", toml_edit::value(enabled));
        let new_text = doc.to_string();
        anyhow::ensure!(
            new_text.len() <= CONFIG_LIMIT,
            crate::error::message(ErrorCode::InvalidRequest, "Configuration exceeds 480 KiB")
        );
        let (validation_text, _) = astra_platform::config_migration::core_for_host(&new_text)?;
        nodes::validate_merged_bundle_in_memory(&instance.config, &validation_text, None)
            .map_err(|err| crate::error::message(ErrorCode::InvalidRequest, format!("{err:#}")))?;

        history::record_snapshot(
            &self.home,
            name,
            &instance.config,
            &format!("SetAutoStart({enabled})"),
            &[(FileScope::Config, instance.config.clone())],
        )?;
        atomic_write(&instance.config, new_text.as_bytes())?;
        if let Some(run) = self.running.get_mut(name) {
            run.config = new_text;
        }
        self.notify();
        let _ = self.state.emit_event(
            None,
            "health_changed",
            &format!("Updated auto_start={enabled} for {name}"),
            Some(astra_ipc::management::v2::EventPayload::HealthChanged {
                instance: name.to_owned(),
            }),
        );
        Ok(format!("auto_start = {enabled}"))
    }

    pub(crate) async fn health_report(&mut self, name: &str) -> Result<HealthReport> {
        let instance = self.registered_instance(name)?;
        let stored = self.state.instance(name)?;
        let mut items = Vec::new();
        let mut incomplete = false;

        // 1. Core process alive check.
        let running_pid = self.running.get(name).and_then(|r| r.child.id());
        let mut runtime_snap: Option<astra_model::runtime::Snapshot> = None;
        if let Some(reason) = self.blocked.get(name) {
            items.push(HealthCheckItem {
                id: "core_alive".into(),
                title: "Core process status".into(),
                severity: HealthSeverity::Error,
                summary: format!("Core blocked on unverified stale session: {reason}"),
                explanation: Some("A previous session left an unverified control endpoint.".into()),
                category: Some("process".into()),
                confidence: Some("high".into()),
                fix_id: None,
                fix_summary: Some("Use ForceTakeover to replace the stale session".into()),
                fix_diff: None,
            });
        } else if let Some(pid) = running_pid {
            match timeout(
                Duration::from_secs(2),
                control::request(&self.socket(name), Command::Status),
            )
            .await
            {
                Ok(Ok(status)) if status.pid == pid => {
                    items.push(HealthCheckItem {
                        id: "core_alive".into(),
                        title: "Core process running".into(),
                        severity: HealthSeverity::Ok,
                        summary: format!("Core PID {pid} active (uptime {}s)", status.uptime_secs),
                        explanation: None,
                        category: Some("process".into()),
                        confidence: Some("high".into()),
                        fix_id: None,
                        fix_summary: None,
                        fix_diff: None,
                    });
                    if let Ok(Ok(snap)) = timeout(
                        Duration::from_secs(2),
                        control::runtime(&self.socket(name), astra_model::runtime::Command::Snapshot),
                    )
                    .await
                    {
                        runtime_snap = Some(snap);
                    } else {
                        incomplete = true;
                    }
                }
                Ok(Ok(_)) | Ok(Err(_)) => {
                    items.push(HealthCheckItem {
                        id: "core_alive".into(),
                        title: "Core process unresponsive".into(),
                        severity: HealthSeverity::Error,
                        summary: format!("Core PID {pid} did not answer control status"),
                        explanation: None,
                        category: Some("process".into()),
                        confidence: Some("high".into()),
                        fix_id: None,
                        fix_summary: None,
                        fix_diff: None,
                    });
                }
                Err(_) => {
                    incomplete = true;
                    items.push(HealthCheckItem {
                        id: "core_alive".into(),
                        title: "Core process status timed out".into(),
                        severity: HealthSeverity::Warn,
                        summary: "Status query timed out".into(),
                        explanation: None,
                        category: Some("process".into()),
                        confidence: Some("medium".into()),
                        fix_id: None,
                        fix_summary: None,
                        fix_diff: None,
                    });
                }
            }
        } else {
            items.push(HealthCheckItem {
                id: "core_alive".into(),
                title: "Core process stopped".into(),
                severity: HealthSeverity::Warn,
                summary: "Profile is not currently running".into(),
                explanation: None,
                category: Some("process".into()),
                confidence: Some("high".into()),
                fix_id: None,
                fix_summary: None,
                fix_diff: None,
            });
        }

        let raw_text = read_config(&instance.config).unwrap_or_default();
        let effective = read_effective_config(&instance.config).unwrap_or_else(|_| raw_text.clone());
        let proxy_cfg = toml::from_str::<astra_model::config::proxy::ProxyConfig>(&effective).ok();

        // 2. Listener ports bound / free check.
        let listeners = parse_listeners_from_config(&effective);
        if running_pid.is_some() {
            let mut unbound = Vec::new();
            let mut bound = Vec::new();
            for (_key, _raw, addr) in &listeners {
                if let Some(addr) = addr {
                    let probe_addr = if addr.ip().is_unspecified() {
                        SocketAddr::new(IpAddr::V4(std::net::Ipv4Addr::LOCALHOST), addr.port())
                    } else {
                        *addr
                    };
                    if std::net::TcpStream::connect_timeout(&probe_addr, Duration::from_millis(300))
                        .is_ok()
                    {
                        bound.push(addr.port().to_string());
                    } else {
                        unbound.push(addr.port().to_string());
                    }
                }
            }
            if !unbound.is_empty() {
                items.push(HealthCheckItem {
                    id: "listener_ports".into(),
                    title: "Local listener port check".into(),
                    severity: HealthSeverity::Warn,
                    summary: format!("Configured port(s) not accepting local TCP: {}", unbound.join(", ")),
                    explanation: None,
                    category: Some("listener".into()),
                    confidence: Some("medium".into()),
                    fix_id: None,
                    fix_summary: None,
                    fix_diff: None,
                });
            } else if !bound.is_empty() {
                items.push(HealthCheckItem {
                    id: "listener_ports".into(),
                    title: "Local listener ports bound".into(),
                    severity: HealthSeverity::Ok,
                    summary: format!("Listening on port(s): {}", bound.join(", ")),
                    explanation: None,
                    category: Some("listener".into()),
                    confidence: Some("high".into()),
                    fix_id: None,
                    fix_summary: None,
                    fix_diff: None,
                });
            }
        } else {
            let handoff_ports = self.running_ports_for(Some(name));
            let conflicts = self.collect_port_conflicts(name, &effective, &handoff_ports);
            if let Some(conflict) = conflicts.first() {
                let (fix_id, fix_summary, fix_diff) = if let Some(suggested) = conflict.suggested_port {
                    let mut diff = String::new();
                    if let Ok(mut doc) = raw_text.parse::<toml_edit::DocumentMut>() {
                        if let Some(old_str) = doc.get(&conflict.listener).and_then(|v| v.as_str()) {
                            let new_str = if let Ok(mut addr) = old_str.parse::<SocketAddr>() {
                                addr.set_port(suggested);
                                addr.to_string()
                            } else {
                                format!("127.0.0.1:{suggested}")
                            };
                            doc.insert(&conflict.listener, toml_edit::value(new_str));
                            diff = history::unified_diff("config.toml", &raw_text, &doc.to_string());
                        }
                    }
                    (
                        Some(format!(
                            "reallocate_port:{}:{}:{}",
                            conflict.listener, conflict.port, suggested
                        )),
                        Some(format!("Reallocate {} to free port {}", conflict.listener, suggested)),
                        Some(diff),
                    )
                } else {
                    (None, None, None)
                };
                items.push(HealthCheckItem {
                    id: "listener_ports".into(),
                    title: format!("Port {} occupied", conflict.port),
                    severity: HealthSeverity::Error,
                    summary: format!(
                        "Listener {} port {} is occupied by another process",
                        conflict.listener, conflict.port
                    ),
                    explanation: conflict
                        .occupant_name
                        .as_ref()
                        .map(|n| format!("Occupied by {n} (PID {:?})", conflict.occupant_pid)),
                    category: Some("listener".into()),
                    confidence: Some("high".into()),
                    fix_id,
                    fix_summary,
                    fix_diff,
                });
            } else {
                items.push(HealthCheckItem {
                    id: "listener_ports".into(),
                    title: "Local listener ports available".into(),
                    severity: HealthSeverity::Ok,
                    summary: "All configured listener ports are available".into(),
                    explanation: None,
                    category: Some("listener".into()),
                    confidence: Some("high".into()),
                    fix_id: None,
                    fix_summary: None,
                    fix_diff: None,
                });
            }
        }

        // 3. System proxy / TUN takeover status.
        if let Some(snap) = &runtime_snap {
            let mismatch = (stored.inbound_takeover.tun && !snap.tun)
                || (stored.inbound_takeover.system_proxy && !snap.system_proxy);
            items.push(HealthCheckItem {
                id: "inbound_takeover".into(),
                title: "System proxy & TUN takeover".into(),
                severity: if mismatch { HealthSeverity::Warn } else { HealthSeverity::Ok },
                summary: format!(
                    "System proxy: {}, TUN: {}",
                    if snap.system_proxy { "on" } else { "off" },
                    if snap.tun { "on" } else { "off" }
                ),
                explanation: mismatch.then(|| "Desired inbound takeover differs from active runtime state".into()),
                category: Some("inbound".into()),
                confidence: Some("high".into()),
                fix_id: None,
                fix_summary: None,
                fix_diff: None,
            });
        } else {
            items.push(HealthCheckItem {
                id: "inbound_takeover".into(),
                title: "Inbound takeover settings".into(),
                severity: HealthSeverity::Ok,
                summary: format!(
                    "Configured: system_proxy={}, tun={}, allow_lan={}",
                    stored.inbound_takeover.system_proxy,
                    stored.inbound_takeover.tun,
                    stored.inbound_takeover.allow_lan
                ),
                explanation: None,
                category: Some("inbound".into()),
                confidence: Some("high".into()),
                fix_id: None,
                fix_summary: None,
                fix_diff: None,
            });
        }

        // 4. Subscription validity.
        let mut sub_issues = Vec::new();
        if let Some(cfg) = &proxy_cfg {
            for (sub_name, sub) in &cfg.subscriptions {
                if let Err(err) = sub.validate() {
                    sub_issues.push(format!("{sub_name}: {err:#}"));
                }
            }
        }
        let sources = nodes::node_sources_for(&instance.config, &self.config_home).unwrap_or_default();
        let total_nodes: usize = sources.iter().map(|s| s.outbound_count).sum::<usize>()
            + proxy_cfg.as_ref().map_or(0, |c| c.outbounds.len());
        if !sub_issues.is_empty() {
            items.push(HealthCheckItem {
                id: "subscriptions".into(),
                title: "Subscription configuration invalid".into(),
                severity: HealthSeverity::Error,
                summary: sub_issues.join("; "),
                explanation: None,
                category: Some("subscription".into()),
                confidence: Some("high".into()),
                fix_id: None,
                fix_summary: None,
                fix_diff: None,
            });
        } else if total_nodes == 0 {
            items.push(HealthCheckItem {
                id: "subscriptions".into(),
                title: "No proxy nodes configured".into(),
                severity: HealthSeverity::Warn,
                summary: "Import nodes or refresh subscriptions before routing proxy traffic".into(),
                explanation: None,
                category: Some("subscription".into()),
                confidence: Some("high".into()),
                fix_id: None,
                fix_summary: None,
                fix_diff: None,
            });
        } else {
            items.push(HealthCheckItem {
                id: "subscriptions".into(),
                title: "Nodes & subscriptions valid".into(),
                severity: HealthSeverity::Ok,
                summary: format!("{total_nodes} outbound node(s) available across {} source(s)", sources.len()),
                explanation: None,
                category: Some("subscription".into()),
                confidence: Some("high".into()),
                fix_id: None,
                fix_summary: None,
                fix_diff: None,
            });
        }

        // 5. Plaintext DNS leak risk check.
        let dns_leak_reason = match proxy_cfg.as_ref().and_then(|c| c.dns.as_ref()) {
            None => Some("No [dns] section configured; domain resolution falls back to plaintext OS/ISP UDP DNS".to_owned()),
            Some(dns) if !dns.enable => Some("Built-in encrypted DNS is disabled (dns.enable = false)".to_owned()),
            Some(dns) => {
                let bad: Vec<&str> = dns
                    .proxy_nameserver
                    .iter()
                    .chain(dns.fallback.iter())
                    .map(String::as_str)
                    .filter(|s| dns_server_is_plaintext(s))
                    .collect();
                if !bad.is_empty() {
                    Some(format!(
                        "Plaintext DNS upstream(s) configured ({}): queries are observable in transit",
                        bad.join(", ")
                    ))
                } else {
                    None
                }
            }
        };
        if let Some(reason) = dns_leak_reason {
            let diff = Self::preview_dns_doh_fix(&raw_text).ok().map(|(d, _)| d);
            items.push(HealthCheckItem {
                id: "plaintext_dns".into(),
                title: "Plaintext DNS leak risk".into(),
                severity: HealthSeverity::Error,
                summary: reason,
                explanation: Some("Switch remote/proxy DNS upstreams to encrypted DoH with Fake-IP enabled.".into()),
                category: Some("risk".into()),
                confidence: Some("high".into()),
                fix_id: Some("dns_doh".into()),
                fix_summary: Some("Enable encrypted DoH DNS (https://1.1.1.1/dns-query) with Fake-IP".into()),
                fix_diff: diff,
            });
        } else {
            items.push(HealthCheckItem {
                id: "plaintext_dns".into(),
                title: "Encrypted DNS active".into(),
                severity: HealthSeverity::Ok,
                summary: "DNS queries use encrypted DoH/DoT upstreams".into(),
                explanation: None,
                category: Some("risk".into()),
                confidence: Some("high".into()),
                fix_id: None,
                fix_summary: None,
                fix_diff: None,
            });
        }

        // 6. Node reachability check.
        if let Some(snap) = &runtime_snap {
            let mut failed_nodes = Vec::new();
            let mut ok_nodes = 0usize;
            for group in &snap.groups {
                for m in &group.members {
                    match m.alive {
                        Some(true) => ok_nodes += 1,
                        Some(false) => failed_nodes.push(m.name.clone()),
                        None => {}
                    }
                }
            }
            if !failed_nodes.is_empty() && ok_nodes == 0 {
                items.push(HealthCheckItem {
                    id: "node_reachability".into(),
                    title: "All tested nodes unreachable".into(),
                    severity: HealthSeverity::Error,
                    summary: format!("Unreachable: {}", failed_nodes.join(", ")),
                    explanation: None,
                    category: Some("connectivity".into()),
                    confidence: Some("high".into()),
                    fix_id: None,
                    fix_summary: None,
                    fix_diff: None,
                });
            } else if !failed_nodes.is_empty() {
                items.push(HealthCheckItem {
                    id: "node_reachability".into(),
                    title: format!("{} node(s) unreachable", failed_nodes.len()),
                    severity: HealthSeverity::Warn,
                    summary: format!("Unreachable: {}", failed_nodes.into_iter().take(4).collect::<Vec<_>>().join(", ")),
                    explanation: None,
                    category: Some("connectivity".into()),
                    confidence: Some("high".into()),
                    fix_id: None,
                    fix_summary: None,
                    fix_diff: None,
                });
            } else {
                items.push(HealthCheckItem {
                    id: "node_reachability".into(),
                    title: "Proxy nodes reachable".into(),
                    severity: HealthSeverity::Ok,
                    summary: if ok_nodes > 0 {
                        format!("{ok_nodes} tested node(s) healthy")
                    } else {
                        "No node failures reported".into()
                    },
                    explanation: None,
                    category: Some("connectivity".into()),
                    confidence: Some(if ok_nodes > 0 { "high" } else { "medium" }.into()),
                    fix_id: None,
                    fix_summary: None,
                    fix_diff: None,
                });
            }
        } else {
            items.push(HealthCheckItem {
                id: "node_reachability".into(),
                title: "Node reachability".into(),
                severity: HealthSeverity::Ok,
                summary: format!("{total_nodes} node(s) configured (connect to run live probes)"),
                explanation: None,
                category: Some("connectivity".into()),
                confidence: Some("medium".into()),
                fix_id: None,
                fix_summary: None,
                fix_diff: None,
            });
        }

        // Sort by severity descending (Error, Warn, Ok).
        items.sort_by(|a, b| b.severity.cmp(&a.severity));

        Ok(HealthReport {
            instance: name.to_owned(),
            sampled_at_ms: crate::registry::now(),
            incomplete,
            items,
        })
    }

    fn preview_dns_doh_fix(raw_text: &str) -> Result<(String, String)> {
        let mut doc = raw_text
            .parse::<toml_edit::DocumentMut>()
            .map_err(|err| crate::error::message(ErrorCode::InvalidRequest, err.to_string()))?;
        let dns_item = doc
            .entry("dns")
            .or_insert_with(|| toml_edit::Item::Table(toml_edit::Table::new()));
        let dns_table = dns_item.as_table_mut().ok_or_else(|| {
            crate::error::message(ErrorCode::InvalidRequest, "dns section must be a table")
        })?;
        dns_table.insert("enable", toml_edit::value(true));
        dns_table.insert("fake_ip", toml_edit::value(true));
        let mut proxy_arr = toml_edit::Array::new();
        proxy_arr.push("https://1.1.1.1/dns-query");
        proxy_arr.push("https://dns.google/dns-query");
        dns_table.insert("proxy_nameserver", toml_edit::Item::Value(toml_edit::Value::Array(proxy_arr)));
        let mut fallback_arr = toml_edit::Array::new();
        fallback_arr.push("https://1.1.1.1/dns-query");
        fallback_arr.push("https://8.8.8.8/dns-query");
        dns_table.insert("fallback", toml_edit::Item::Value(toml_edit::Value::Array(fallback_arr)));
        let updated = doc.to_string();
        let diff = history::unified_diff("config.toml", raw_text, &updated);
        Ok((diff, updated))
    }

    pub(crate) async fn apply_fix(&mut self, name: &str, fix_id: &str) -> Result<SaveOutcome> {
        let instance = self.instance(name)?;
        let original = read_config(&instance.config)?;

        let (summary, updated) = if fix_id == "dns_doh" || fix_id == "dns_proxy" {
            let (_diff, updated) = Self::preview_dns_doh_fix(&original)?;
            (format!("ApplyFix({fix_id})"), updated)
        } else if let Some(rest) = fix_id.strip_prefix("reallocate_port:") {
            let parts: Vec<&str> = rest.split(':').collect();
            anyhow::ensure!(
                parts.len() == 3,
                crate::error::message(ErrorCode::InvalidRequest, "Invalid reallocate_port fix_id")
            );
            let listener = parts[0];
            anyhow::ensure!(
                matches!(listener, "socks5_listen" | "http_listen" | "mixed_listen"),
                crate::error::message(ErrorCode::InvalidRequest, "Unsupported listener in fix_id")
            );
            let new_port: u16 = parts[2].parse().map_err(|_| {
                crate::error::message(ErrorCode::InvalidRequest, "Invalid target port in fix_id")
            })?;
            anyhow::ensure!(
                new_port > 0,
                crate::error::message(ErrorCode::InvalidRequest, "Port must be nonzero")
            );
            let mut doc = original
                .parse::<toml_edit::DocumentMut>()
                .map_err(|err| crate::error::message(ErrorCode::InvalidRequest, err.to_string()))?;
            let current = doc
                .get(listener)
                .and_then(|v| v.as_str())
                .unwrap_or("127.0.0.1:1080");
            let new_addr = if let Ok(mut addr) = current.parse::<SocketAddr>() {
                addr.set_port(new_port);
                addr
            } else {
                SocketAddr::new(IpAddr::V4(std::net::Ipv4Addr::LOCALHOST), new_port)
            };
            anyhow::ensure!(
                is_port_free(new_addr),
                crate::error::message(
                    ErrorCode::Conflict,
                    format!("Target port {new_port} is no longer free")
                )
            );
            doc.insert(listener, toml_edit::value(new_addr.to_string()));
            (format!("ApplyFix({fix_id})"), doc.to_string())
        } else {
            return Err(crate::error::message(
                ErrorCode::InvalidRequest,
                format!("Unknown fix_id: {fix_id}"),
            ));
        };

        anyhow::ensure!(
            updated.len() <= CONFIG_LIMIT,
            crate::error::message(ErrorCode::InvalidRequest, "Configuration exceeds 480 KiB")
        );
        let (validation_text, _) = astra_platform::config_migration::core_for_host(&updated)?;
        nodes::validate_merged_bundle_in_memory(&instance.config, &validation_text, None)
            .map_err(|err| crate::error::message(ErrorCode::InvalidRequest, format!("{err:#}")))?;

        history::record_snapshot(
            &self.home,
            name,
            &instance.config,
            &summary,
            &[(FileScope::Config, instance.config.clone())],
        )?;
        let backups = self.home.join("backups");
        private_dir(&backups)?;
        atomic_write(&backups.join(format!("{name}.toml.bak")), original.as_bytes())?;
        atomic_write(&instance.config, updated.as_bytes())?;

        let outcome = self
            .reload_or_rollback(name, &instance.config, &instance.config, Some(&original))
            .await?;
        let _ = self.state.emit_event(
            None,
            "health_changed",
            &format!("Applied fix {fix_id} to {name}"),
            Some(astra_ipc::management::v2::EventPayload::HealthChanged {
                instance: name.to_owned(),
            }),
        );
        Ok(outcome)
    }
}
