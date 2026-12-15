//! Strongly-typed bincode telemetry stream over the owner-only control pipe.
use super::*;
use astra_model::runtime::{Connection, DnsQuery, Group, ProcessMetrics, RuntimeView};
use astra_platform::platform::{connect_trusted, peer_process_id, LocalStream};
use std::{
    collections::{HashMap, HashSet},
    future::Future,
    path::Path,
    pin::Pin,
    sync::Arc,
};
use tokio::sync::{mpsc, watch};

pub(super) enum Source {
    Legacy(String),
    View(RuntimeView),
}

impl Source {
    pub(super) fn json(self) -> Result<String, String> {
        match self {
            Self::Legacy(raw) => Ok(raw),
            Self::View(view) => serde_json::to_string(&view).map_err(|e| e.to_string()),
        }
    }

    fn view(self) -> Result<RuntimeView, String> {
        match self {
            Self::Legacy(raw) => serde_json::from_str(&raw).map_err(|e| e.to_string()),
            Self::View(view) => Ok(view),
        }
    }
}

pub(super) type Provider =
    Arc<dyn Fn(u8) -> Pin<Box<dyn Future<Output = Result<Source, String>> + Send>> + Send + Sync>;

pub(super) struct HubSample {
    pub result: Result<TelemetryBaseline, String>,
}

struct Listener {
    revision: u64,
    spec: Subscription,
    due: tokio::time::Instant,
    tx: watch::Sender<Option<(u64, Arc<HubSample>)>>,
}

#[derive(Clone)]
pub(super) struct Hub(Option<mpsc::Sender<Listener>>, Instant);

impl Hub {
    pub(super) fn version(&self) -> u16 {
        if self.0.is_some() {
            TYPED_STREAM_VERSION
        } else {
            0
        }
    }

    pub(super) fn new(provider: Option<Provider>, start: Instant) -> Self {
        let Some(provider) = provider else {
            return Self(None, start);
        };
        let (tx, mut rx) = mpsc::channel::<Listener>(64);
        tokio::spawn(async move {
            let mut listeners = Vec::<Listener>::new();
            let sampler = Arc::new(std::sync::Mutex::new(
                astra_platform::monitor::Sampler::default(),
            ));
            let mut prev_counters: Option<(Instant, u64, u64)> = None;

            loop {
                listeners.retain(|l| !l.tx.is_closed());
                astra_model::observe::gauge!("ipc.subscriptions", "活动遥测订阅", "count")
                    .set(listeners.len() as u64);
                let now = tokio::time::Instant::now();
                let next = listeners.iter().map(|l| l.due).min();
                tokio::select! {
                    item = rx.recv() => {
                        match item {
                            Some(l) => listeners.push(l),
                            None => break,
                        }
                        continue;
                    }
                    _ = tokio::time::sleep_until(next.unwrap_or(now + Duration::from_secs(60))), if next.is_some() => {}
                }

                let now = tokio::time::Instant::now();
                // Batch subscribers whose deadlines fall in the same 20 ms window.
                let due = now + Duration::from_millis(20);
                let mut mask = 0u8;
                let mut targets = Vec::new();
                for l in &mut listeners {
                    if l.due <= due && !l.tx.is_closed() {
                        mask |= l.spec.topics;
                        l.due = now + Duration::from_millis(l.spec.interval_ms.clamp(100, 5000));
                        l.revision += 1;
                        targets.push((&l.tx, l.revision));
                    }
                }
                if targets.is_empty() {
                    continue;
                }

                let sample_start = Instant::now();
                let result = async {
                    let raw = timeout(Duration::from_secs(10), provider(mask))
                        .await
                        .map_err(|_| "sampling timeout".to_owned())??;
                    let view = raw.view()?;
                    let process = if mask & topics::PROCESS != 0 {
                        let sampler_ref = sampler.clone();
                        let pid = std::process::id();
                        tokio::task::spawn_blocking(move || {
                            sampler_ref
                                .lock()
                                .ok()
                                .and_then(|mut s| s.sample(pid).ok())
                                .map(|sample| ProcessMetrics {
                                    cpu_percent: sample.cpu_percent,
                                    rss_bytes: Some(sample.memory_bytes),
                                    vms_bytes: sample.virtual_memory_bytes,
                                })
                                .unwrap_or_default()
                        })
                        .await
                        .unwrap_or_default()
                    } else {
                        ProcessMetrics::default()
                    };

                    let sampled_instant = Instant::now();
                    let (upload_bps, download_bps) =
                        if let Some((prev_at, prev_up, prev_down)) = prev_counters {
                            let elapsed = sampled_instant.duration_since(prev_at).as_secs_f64();
                            if elapsed > 0.0 {
                                (
                                    ((view.snapshot.upload.saturating_sub(prev_up) as f64)
                                        / elapsed)
                                        .round()
                                        .max(0.0) as u64,
                                    ((view.snapshot.download.saturating_sub(prev_down) as f64)
                                        / elapsed)
                                        .round()
                                        .max(0.0) as u64,
                                )
                            } else {
                                (0, 0)
                            }
                        } else {
                            (0, 0)
                        };
                    prev_counters =
                        Some((sampled_instant, view.snapshot.upload, view.snapshot.download));

                    let internal = (mask & topics::MONITOR != 0).then(|| {
                        astra_model::observe::snapshot(astra_platform::lifecycle::boot_id())
                    });

                    Ok(TelemetryBaseline {
                        view,
                        process,
                        upload_bps,
                        download_bps,
                        sampled_at_ms: crate::progress::now_ms(),
                        applied: super::applied_snapshot(),
                        internal,
                    })
                }
                .await;

                astra_model::observe::gauge!("ipc.sample_us", "遥测采样耗时", "us")
                    .set(sample_start.elapsed().as_micros() as u64);

                let sample = Arc::new(HubSample { result });
                for (tx, revision) in targets {
                    tx.send_replace(Some((revision, sample.clone())));
                }
            }
        });
        Self(Some(tx), start)
    }

    pub(super) async fn subscribe(
        &self,
        spec: Subscription,
    ) -> io::Result<watch::Receiver<Option<(u64, Arc<HubSample>)>>> {
        let (tx, rx) = watch::channel(None);
        self.0
            .as_ref()
            .ok_or_else(|| io::Error::other("Runtime telemetry is not supported by this core"))?
            .send(Listener {
                revision: 0,
                spec,
                due: tokio::time::Instant::now(),
                tx,
            })
            .await
            .map_err(io::Error::other)?;
        Ok(rx)
    }

    pub(super) async fn serve(self, stream: LocalStream, mut spec: Subscription) -> io::Result<()> {
        let (mut reader, mut writer) = tokio::io::split(stream);
        let mut samples = self.subscribe(spec).await?;
        let _guard = astra_model::observe::gauge!("ipc.streams", "活动遥测连接", "count").enter();
        let mut previous: Option<TelemetryBaseline> = None;
        let mut seq = 0u64;
        let mut last_revision = 0u64;
        let mut force_reset = false;
        let mut command = Box::pin(crate::receive_management::<StreamCommand>(&mut reader));

        loop {
            let payload = tokio::select! {
                result = &mut command => {
                    match result? {
                        StreamCommand::Unsubscribe => return Ok(()),
                        StreamCommand::UpdateSubscription(s) => {
                            spec = s;
                            samples = self.subscribe(s).await?;
                            last_revision = 0;
                        }
                        StreamCommand::Resync => {
                            astra_model::observe::counter!("ipc.resync", "遥测重同步").add(1);
                        }
                    }
                    previous = None;
                    force_reset = true;
                    drop(command);
                    command = Box::pin(crate::receive_management(&mut reader));
                    continue;
                }
                _ = tokio::time::sleep(Duration::from_secs(5)) => TypedStreamPayload::Heartbeat,
                changed = samples.changed() => {
                    changed.map_err(io::Error::other)?;
                    let Some((revision, sample)) = samples.borrow_and_update().clone() else {
                        continue;
                    };
                    if revision != last_revision + 1 {
                        astra_model::observe::counter!("ipc.stream_overflow", "遥测队列覆盖").add(1);
                        previous = None;
                        force_reset = true;
                    }
                    last_revision = revision;
                    match &sample.result {
                        Err(e) => TypedStreamPayload::Error(e.clone()),
                        Ok(full) => {
                            let mut baseline = full.clone();
                            project(&mut baseline, spec.topics);
                            let payload = encode_payload(previous.as_ref(), &baseline, force_reset)?;
                            previous = Some(baseline);
                            force_reset = false;
                            payload
                        }
                    }
                }
            };

            seq += 1;
            let frame = TypedStreamFrame {
                version: TYPED_STREAM_VERSION,
                boot_id: astra_platform::lifecycle::boot_id().into(),
                subscription: spec.id,
                sequence: seq,
                elapsed_ms: self.1.elapsed().as_millis() as u64,
                payload,
            };
            astra_model::observe::counter!("ipc.stream_tx_bytes", "遥测发送字节数")
                .add(4 + bincode::serialized_size(&frame).unwrap_or_default());
            timeout(
                Duration::from_secs(5),
                crate::send_management(&mut writer, &frame),
            )
            .await
            .map_err(io::Error::other)??;
        }
    }

    pub(super) async fn serve_legacy(
        self,
        mut stream: LocalStream,
        interval_ms: u64,
        session: bool,
    ) -> io::Result<()> {
        use tokio::io::AsyncReadExt;
        let spec = Subscription {
            id: 0,
            interval_ms: interval_ms.clamp(100, 5000),
            topics: topics::FULL,
        };
        let mut samples = match self.subscribe(spec).await {
            Ok(rx) => rx,
            Err(error) => {
                let reply = Response::Telemetry(Err(error.to_string()));
                return server::write_response(&mut stream, reply, session).await;
            }
        };
        let _guard = astra_model::observe::gauge!("ipc.streams", "活动遥测连接", "count").enter();
        loop {
            tokio::select! {
                changed = samples.changed() => {
                    changed.map_err(io::Error::other)?;
                }
                _ = stream.read_u8() => return Ok(()),
            }
            let Some((_, sample)) = samples.borrow_and_update().clone() else {
                continue;
            };
            let reply = match &sample.result {
                Ok(baseline) => Response::Telemetry(Ok(astra_model::runtime::TelemetryFrame {
                    view: baseline.view.clone(),
                    process: baseline.process,
                    upload_bps: baseline.upload_bps,
                    download_bps: baseline.download_bps,
                    sampled_at_ms: baseline.sampled_at_ms,
                })),
                Err(error) => Response::Telemetry(Err(error.clone())),
            };
            server::write_response(&mut stream, reply, session).await?;
        }
    }
}

pub fn project(baseline: &mut TelemetryBaseline, mask: u8) {
    use topics::*;
    let s = &mut baseline.view.snapshot;
    if let Some(t) = &mut baseline.view.telemetry {
        if mask & DNS == 0 {
            t.dns = None;
            t.dns_resolver = None;
        }
        if mask & OVERVIEW == 0 {
            t.egress = None;
            t.top_hosts.clear();
        }
        if mask & (GROUPS | OVERVIEW | CONNECTIONS) == 0 {
            t.chains = None;
        }
        if let Some(chains) = &mut t.chains {
            if mask & CONNECTIONS == 0 {
                chains.connections.clear();
            }
            if mask & (GROUPS | OVERVIEW) == 0 {
                chains.previews.clear();
            }
        }
    }
    if mask & CONNECTIONS == 0 {
        s.connections.clear();
    }
    if mask & (GROUPS | OVERVIEW) == 0 {
        s.groups.clear();
    }
    if mask & MONITOR == 0 {
        baseline.internal = None;
    }
    if mask & PROCESS == 0 {
        baseline.process = ProcessMetrics::default();
    }
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid telemetry baseline")
}

fn connections_equivalent(
    old: &Connection,
    old_sample_ms: u64,
    new: &Connection,
    new_sample_ms: u64,
) -> bool {
    if old.id != new.id
        || old.source != new.source
        || old.host != new.host
        || old.port != new.port
        || old.network != new.network
        || old.inbound != new.inbound
        || old.outbound != new.outbound
        || old.upload != new.upload
        || old.download != new.download
        || old.process != new.process
    {
        return false;
    }
    if old.elapsed_ms == new.elapsed_ms {
        return true;
    }
    if old_sample_ms >= old.elapsed_ms && new_sample_ms >= new.elapsed_ms {
        let old_start = old_sample_ms - old.elapsed_ms;
        let new_start = new_sample_ms - new.elapsed_ms;
        old_start.abs_diff(new_start) <= 5
    } else {
        false
    }
}

fn diff_keyed<K, V, FKey, FEq>(
    old: &[V],
    new: &[V],
    key_of: FKey,
    eq: FEq,
) -> Option<KeyedDelta<K, V>>
where
    K: Clone + Eq + std::hash::Hash,
    V: Clone,
    FKey: Fn(&V) -> K,
    FEq: Fn(&V, &V) -> bool,
{
    let old_map: HashMap<K, &V> = old.iter().map(|v| (key_of(v), v)).collect();
    let new_keys: Vec<K> = new.iter().map(&key_of).collect();
    let new_set: HashSet<&K> = new_keys.iter().collect();

    let mut upserted = Vec::new();
    for item in new {
        let k = key_of(item);
        match old_map.get(&k) {
            Some(prev) if eq(prev, item) => {}
            _ => upserted.push(item.clone()),
        }
    }

    let removed: Vec<K> = old
        .iter()
        .map(&key_of)
        .filter(|k| !new_set.contains(k))
        .collect();

    let old_keys: Vec<K> = old.iter().map(&key_of).collect();
    let order = if old_keys != new_keys {
        Some(new_keys)
    } else {
        None
    };

    if order.is_none() && upserted.is_empty() && removed.is_empty() {
        None
    } else {
        Some(KeyedDelta {
            order,
            upserted,
            removed,
        })
    }
}

fn apply_keyed<K, V, FKey>(
    list: &mut Vec<V>,
    delta: KeyedDelta<K, V>,
    key_of: FKey,
) -> io::Result<HashSet<K>>
where
    K: Clone + Eq + std::hash::Hash,
    FKey: Fn(&V) -> K,
{
    let old_order: Vec<K> = list.iter().map(&key_of).collect();
    let mut map: HashMap<K, V> = list.drain(..).map(|v| (key_of(&v), v)).collect();
    for key in &delta.removed {
        map.remove(key);
    }
    let mut upserted_keys = HashSet::with_capacity(delta.upserted.len());
    for item in delta.upserted {
        let key = key_of(&item);
        upserted_keys.insert(key.clone());
        map.insert(key, item);
    }
    let final_order = delta.order.unwrap_or(old_order);
    list.reserve(final_order.len());
    for key in final_order {
        let item = map.remove(&key).ok_or_else(invalid)?;
        list.push(item);
    }
    if !map.is_empty() {
        return Err(invalid());
    }
    Ok(upserted_keys)
}

pub fn compute_delta(old: &TelemetryBaseline, new: &TelemetryBaseline) -> TelemetryDelta {
    let old_sample_ms = old
        .view
        .telemetry
        .as_ref()
        .map(|t| t.sample_elapsed_ms)
        .unwrap_or(0);
    let new_sample_ms = new
        .view
        .telemetry
        .as_ref()
        .map(|t| t.sample_elapsed_ms)
        .unwrap_or(0);

    let os = &old.view.snapshot;
    let ns = &new.view.snapshot;
    let snap_delta = SnapshotDelta {
        pid: (os.pid != ns.pid).then_some(ns.pid),
        mode: (os.mode != ns.mode).then_some(ns.mode),
        system_proxy: (os.system_proxy != ns.system_proxy).then_some(ns.system_proxy),
        tun: (os.tun != ns.tun).then_some(ns.tun),
        allow_lan: (os.allow_lan != ns.allow_lan).then_some(ns.allow_lan),
        upload: (os.upload != ns.upload).then_some(ns.upload),
        download: (os.download != ns.download).then_some(ns.download),
        proxy_upload: (os.proxy_upload != ns.proxy_upload).then_some(ns.proxy_upload),
        proxy_download: (os.proxy_download != ns.proxy_download).then_some(ns.proxy_download),
        active: (os.active != ns.active).then_some(ns.active),
        total: (os.total != ns.total).then_some(ns.total),
        truncated: (os.truncated != ns.truncated).then_some(ns.truncated),
        connections: diff_keyed(
            &os.connections,
            &ns.connections,
            |c: &Connection| c.id,
            |a, b| connections_equivalent(a, old_sample_ms, b, new_sample_ms),
        ),
        groups: diff_keyed(
            &os.groups,
            &ns.groups,
            |g: &Group| g.name.clone(),
            |a, b| a == b,
        ),
    };
    let snapshot = if snap_delta != SnapshotDelta::default() {
        Some(snap_delta)
    } else {
        None
    };

    let telemetry = match (&old.view.telemetry, &new.view.telemetry) {
        (Some(ot), Some(nt)) => {
            let (dns_truncated, dns_records, dns_cleared) = match (&ot.dns, &nt.dns) {
                (None, None) => (None, None, false),
                (Some(_), None) => (None, None, true),
                (None, Some(nd)) => (
                    Some(nd.truncated),
                    diff_keyed(
                        &[],
                        &nd.records,
                        |q: &DnsQuery| (q.resolver.clone(), q.id),
                        |a, b| a == b,
                    ),
                    false,
                ),
                (Some(od), Some(nd)) => (
                    (od.truncated != nd.truncated).then_some(nd.truncated),
                    diff_keyed(
                        &od.records,
                        &nd.records,
                        |q: &DnsQuery| (q.resolver.clone(), q.id),
                        |a, b| a == b,
                    ),
                    false,
                ),
            };
            let t_delta = TelemetryFieldsDelta {
                host_boot_id: (ot.host_boot_id != nt.host_boot_id)
                    .then(|| nt.host_boot_id.clone()),
                active_generation: (ot.active_generation != nt.active_generation)
                    .then_some(nt.active_generation),
                ingress_paused: (ot.ingress_paused != nt.ingress_paused)
                    .then_some(nt.ingress_paused),
                sample_sequence: (ot.sample_sequence != nt.sample_sequence)
                    .then_some(nt.sample_sequence),
                sample_elapsed_ms: (ot.sample_elapsed_ms != nt.sample_elapsed_ms)
                    .then_some(nt.sample_elapsed_ms),
                sample_age_ms: (ot.sample_age_ms != nt.sample_age_ms).then_some(nt.sample_age_ms),
                coverage: (ot.coverage != nt.coverage).then_some(nt.coverage),
                generations: (ot.generations != nt.generations).then(|| nt.generations.clone()),
                connection_generations: (ot.connection_generations != nt.connection_generations)
                    .then(|| nt.connection_generations.clone()),
                traffic: (ot.traffic != nt.traffic).then(|| nt.traffic.clone()),
                dns_truncated,
                dns_records,
                dns_cleared,
                dns_resolver: (ot.dns_resolver != nt.dns_resolver)
                    .then(|| nt.dns_resolver.clone()),
                egress: (ot.egress != nt.egress).then(|| nt.egress.clone()),
                chains: (ot.chains != nt.chains).then(|| nt.chains.clone()),
                top_hosts: (ot.top_hosts != nt.top_hosts).then(|| nt.top_hosts.clone()),
            };
            if t_delta != TelemetryFieldsDelta::default() {
                Some(t_delta)
            } else {
                None
            }
        }
        _ => None,
    };

    TelemetryDelta {
        snapshot,
        telemetry,
        process: (old.process != new.process).then_some(new.process),
        upload_bps: (old.upload_bps != new.upload_bps).then_some(new.upload_bps),
        download_bps: (old.download_bps != new.download_bps).then_some(new.download_bps),
        sampled_at_ms: new.sampled_at_ms,
        applied: (old.applied != new.applied).then(|| new.applied.clone()),
        internal: (old.internal != new.internal).then(|| new.internal.clone()),
    }
}

pub fn apply_delta(base: &mut TelemetryBaseline, delta: TelemetryDelta) -> io::Result<()> {
    let old_sample_ms = base
        .view
        .telemetry
        .as_ref()
        .map(|t| t.sample_elapsed_ms)
        .unwrap_or(0);

    let mut upserted_conn_ids = HashSet::new();
    if let Some(sd) = delta.snapshot {
        let s = &mut base.view.snapshot;
        if let Some(v) = sd.pid {
            s.pid = v;
        }
        if let Some(v) = sd.mode {
            s.mode = v;
        }
        if let Some(v) = sd.system_proxy {
            s.system_proxy = v;
        }
        if let Some(v) = sd.tun {
            s.tun = v;
        }
        if let Some(v) = sd.allow_lan {
            s.allow_lan = v;
        }
        if let Some(v) = sd.upload {
            s.upload = v;
        }
        if let Some(v) = sd.download {
            s.download = v;
        }
        if let Some(v) = sd.proxy_upload {
            s.proxy_upload = v;
        }
        if let Some(v) = sd.proxy_download {
            s.proxy_download = v;
        }
        if let Some(v) = sd.active {
            s.active = v;
        }
        if let Some(v) = sd.total {
            s.total = v;
        }
        if let Some(v) = sd.truncated {
            s.truncated = v;
        }
        if let Some(cd) = sd.connections {
            upserted_conn_ids = apply_keyed(&mut s.connections, cd, |c: &Connection| c.id)?;
        }
        if let Some(gd) = sd.groups {
            apply_keyed(&mut s.groups, gd, |g: &Group| g.name.clone())?;
        }
    }

    if let Some(td) = delta.telemetry {
        let t = base.view.telemetry.get_or_insert_with(Default::default);
        if let Some(v) = td.host_boot_id {
            t.host_boot_id = v;
        }
        if let Some(v) = td.active_generation {
            t.active_generation = v;
        }
        if let Some(v) = td.ingress_paused {
            t.ingress_paused = v;
        }
        if let Some(v) = td.sample_sequence {
            t.sample_sequence = v;
        }
        if let Some(v) = td.sample_elapsed_ms {
            t.sample_elapsed_ms = v;
        }
        if let Some(v) = td.sample_age_ms {
            t.sample_age_ms = v;
        }
        if let Some(v) = td.coverage {
            t.coverage = v;
        }
        if let Some(v) = td.generations {
            t.generations = v;
        }
        if let Some(v) = td.connection_generations {
            t.connection_generations = v;
        }
        if let Some(v) = td.traffic {
            t.traffic = v;
        }
        if td.dns_cleared {
            t.dns = None;
        } else if td.dns_truncated.is_some() || td.dns_records.is_some() {
            let dns = t.dns.get_or_insert_with(Default::default);
            if let Some(v) = td.dns_truncated {
                dns.truncated = v;
            }
            if let Some(rd) = td.dns_records {
                apply_keyed(&mut dns.records, rd, |q: &DnsQuery| {
                    (q.resolver.clone(), q.id)
                })?;
            }
        }
        if let Some(v) = td.dns_resolver {
            t.dns_resolver = v;
        }
        if let Some(v) = td.egress {
            t.egress = v;
        }
        if let Some(v) = td.chains {
            t.chains = v;
        }
        if let Some(v) = td.top_hosts {
            t.top_hosts = v;
        }
    }

    let new_sample_ms = base
        .view
        .telemetry
        .as_ref()
        .map(|t| t.sample_elapsed_ms)
        .unwrap_or(0);
    let dt = new_sample_ms.saturating_sub(old_sample_ms);
    if dt > 0 {
        for conn in &mut base.view.snapshot.connections {
            if !upserted_conn_ids.contains(&conn.id) {
                conn.elapsed_ms = conn.elapsed_ms.saturating_add(dt);
            }
        }
    }

    if let Some(v) = delta.process {
        base.process = v;
    }
    if let Some(v) = delta.upload_bps {
        base.upload_bps = v;
    }
    if let Some(v) = delta.download_bps {
        base.download_bps = v;
    }
    base.sampled_at_ms = delta.sampled_at_ms;
    if let Some(v) = delta.applied {
        base.applied = v;
    }
    if let Some(v) = delta.internal {
        base.internal = v;
    }
    Ok(())
}

pub fn encode_payload(
    prev: Option<&TelemetryBaseline>,
    current: &TelemetryBaseline,
    force_reset: bool,
) -> io::Result<TypedStreamPayload> {
    if let Some(old) = prev {
        if !force_reset {
            let same_gen = old
                .view
                .telemetry
                .as_ref()
                .and_then(|t| t.active_generation)
                == current
                    .view
                    .telemetry
                    .as_ref()
                    .and_then(|t| t.active_generation);
            let same_telemetry_presence =
                old.view.telemetry.is_some() == current.view.telemetry.is_some();
            if same_gen && same_telemetry_presence {
                let delta = compute_delta(old, current);
                let delta_size = bincode::serialized_size(&delta)
                    .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
                let baseline_size = bincode::serialized_size(current)
                    .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
                if delta_size < baseline_size {
                    return Ok(TypedStreamPayload::Delta(Box::new(delta)));
                }
                return Ok(TypedStreamPayload::Reset(Box::new(current.clone())));
            }
        }
        return Ok(TypedStreamPayload::Reset(Box::new(current.clone())));
    }
    if force_reset {
        Ok(TypedStreamPayload::Reset(Box::new(current.clone())))
    } else {
        Ok(TypedStreamPayload::Snapshot(Box::new(current.clone())))
    }
}

#[derive(Clone, Debug)]
pub struct Reading {
    pub topics: u8,
    pub identity: Identity,
    pub uptime_ms: u64,
    pub baseline: TelemetryBaseline,
}

async fn open(path: &Path, id: &Identity, command: Command) -> io::Result<LocalStream> {
    let mut stream = connect_trusted(path).await?;
    if peer_process_id(&stream)? != id.process.pid {
        return Err(invalid());
    }
    crate::send(
        &mut stream,
        &Request {
            api_version: crate::API_VERSION,
            expected_boot_id: Some(id.boot_id.clone()),
            command,
        },
    )
    .await?;
    Ok(stream)
}

pub async fn capabilities(path: &Path, id: &Identity) -> io::Result<u16> {
    let mut s = timeout(
        Duration::from_secs(3),
        open(path, id, Command::Capabilities),
    )
    .await
    .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "capabilities timeout"))??;
    match timeout(Duration::from_secs(3), crate::receive(&mut s))
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "capabilities reply timeout"))?
    {
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::UnexpectedEof
                    | io::ErrorKind::BrokenPipe
                    | io::ErrorKind::ConnectionReset
            ) =>
        {
            Ok(0)
        }
        other => other,
    }
}

/// A single reader owns the typed frame decoder even across subscription updates.
pub async fn watch_telemetry_stream(
    path: &Path,
    mut id: Identity,
    mut spec_rx: watch::Receiver<Subscription>,
    out: watch::Sender<Option<Reading>>,
) -> io::Result<()> {
    let mut spec = *spec_rx.borrow_and_update();
    let stream = timeout(
        Duration::from_secs(3),
        open(
            path,
            &id,
            Command::WatchTelemetryStream { subscription: spec },
        ),
    )
    .await
    .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "watch telemetry stream timeout"))??;
    let (mut reader, mut writer) = tokio::io::split(stream);
    let mut seq = 0u64;
    let mut base: Option<TelemetryBaseline> = None;

    loop {
        let read = timeout(
            Duration::from_secs(15),
            crate::receive_management::<TypedStreamFrame>(&mut reader),
        );
        tokio::pin!(read);
        let frame = loop {
            tokio::select! {
                changed = spec_rx.changed() => {
                    if changed.is_err() {
                        let _ = crate::send_management(&mut writer, &StreamCommand::Unsubscribe).await;
                        return Ok(());
                    }
                    spec = *spec_rx.borrow_and_update();
                    base = None;
                    crate::send_management(&mut writer, &StreamCommand::UpdateSubscription(spec)).await?;
                }
                result = &mut read => {
                    break result.map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "telemetry stream read timeout"))??;
                }
            }
        };

        astra_model::observe::counter!("ipc.stream_rx_bytes", "遥测接收字节数")
            .add(4 + bincode::serialized_size(&frame).unwrap_or_default());

        if frame.version != TYPED_STREAM_VERSION || frame.boot_id != id.boot_id {
            return Err(invalid());
        }

        let gap = frame.sequence != seq + 1;
        seq = frame.sequence;
        if frame.subscription != spec.id {
            continue;
        }
        if gap {
            base = None;
            crate::send_management(&mut writer, &StreamCommand::Resync).await?;
            continue;
        }

        match frame.payload {
            TypedStreamPayload::Error(message) => return Err(io::Error::other(message)),
            TypedStreamPayload::Heartbeat => continue,
            TypedStreamPayload::Snapshot(snapshot) | TypedStreamPayload::Reset(snapshot) => {
                base = Some(*snapshot);
            }
            TypedStreamPayload::Delta(delta) => {
                let Some(current) = base.as_mut() else {
                    continue;
                };
                apply_delta(current, *delta)?;
            }
        }

        let baseline = base.clone().ok_or_else(invalid)?;
        if baseline.view.snapshot.pid != id.process.pid
            || baseline
                .view
                .telemetry
                .as_ref()
                .is_some_and(|t| t.host_boot_id != id.boot_id)
        {
            return Err(invalid());
        }
        id.applied = baseline.applied.clone();

        if out
            .send(Some(Reading {
                topics: spec.topics,
                identity: id.clone(),
                uptime_ms: frame.elapsed_ms,
                baseline,
            }))
            .is_err()
        {
            return Ok(());
        }
    }
}
