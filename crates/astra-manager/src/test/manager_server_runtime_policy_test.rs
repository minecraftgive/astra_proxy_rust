use super::*;

impl InstanceSupervisor {
    /// Exercise the real Agent -> InstanceSupervisor -> Work path without launching
    /// cores, querying SCM, or invoking UAC.
    pub(crate) async fn with_test_actor(
        home: PathBuf,
        mut handle: impl FnMut(SupervisorCommand, bool) -> Result<SupervisorResult> + Send + 'static,
    ) -> Result<(Self, tokio::task::JoinHandle<()>)> {
        astra_platform::storage::private_dir(&home.join("state"))?;
        let manager = Manager::load_with_runtime(
            home.join("state"),
            home.join("config"),
            home.join("bin"),
            Some(home.join("runtime")),
        )
        .await?;
        let hub = Hub::new(&manager)?;
        let (sender, mut requests) = mpsc::channel::<Work>(8);
        let (stopped, _stop) = mpsc::channel(1);
        let task = tokio::spawn(async move {
            while let Some(work) = requests.recv().await {
                let _ = work
                    .reply
                    .send(handle(work.command, work.allow_runtime_uac));
            }
        });
        Ok((
            Self {
                hub,
                sender,
                stopped,
                diagnostics: Arc::new(Semaphore::new(1)),
                probes: Default::default(),
            },
            task,
        ))
    }
}

#[tokio::test]
async fn in_process_actor_preserves_typed_errors_and_context() {
    let home = tempfile::tempdir().unwrap();
    let (client, actor) =
        InstanceSupervisor::with_test_actor(home.path().to_path_buf(), |_, _| {
            Err(
                crate::error::message(astra_management::v2::ErrorCode::Conflict, "名称已被使用")
                    .context("native action"),
            )
        })
        .await
        .unwrap();
    let error = client
        .execute(SupervisorCommand::Start("proxy".into()))
        .await
        .unwrap_err();
    assert!(matches!(
        crate::error::code(&error),
        astra_management::v2::ErrorCode::Conflict
    ));
    assert!(format!("{error:#}").contains("名称已被使用"));
    actor.abort();
}

#[tokio::test]
async fn ordinary_dns_telemetry_survives_runtime_query_and_live_subscription() {
    use astra_model::runtime::{
        Coverage, DnsQuery, DnsQueryLog, DnsResolverStatus, RuntimeTelemetry, RuntimeView, Snapshot,
    };
    let home = tempfile::tempdir().unwrap();
    let (client, actor) =
        InstanceSupervisor::with_test_actor(home.path().to_path_buf(), |_, _| {
            panic!("read must not reach mutation actor")
        })
        .await
        .unwrap();
    let core_socket = home.path().join("c.sock");
    let fail = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let failure = fail.clone();
    let sequence = AtomicU64::new(0);
    let core = control::Control::bind(Some(core_socket.clone()))
        .unwrap()
        .with_runtime_telemetry(move || {
            let fail = failure.load(Ordering::Relaxed);
            let sequence = sequence.fetch_add(1, Ordering::Relaxed) + 1;
            async move {
                if fail {
                    return Err("sample failed".into());
                }
                serde_json::to_string(&RuntimeView {
                    snapshot: Snapshot {
                        pid: std::process::id(),
                        ..Default::default()
                    },
                    telemetry: Some(RuntimeTelemetry {
                        host_boot_id: astra_platform::lifecycle::boot_id().into(),
                        active_generation: Some(1),
                        sample_sequence: sequence,
                        coverage: Coverage::Complete,
                        dns: Some(Box::new(DnsQueryLog {
                            records: vec![DnsQuery {
                                domain: "ordinary.example".into(),
                                ..Default::default()
                            }],
                            truncated: false,
                        })),
                        dns_resolver: Some(Box::new(DnsResolverStatus {
                            enabled: true,
                            ..Default::default()
                        })),
                        ..Default::default()
                    }),
                })
                .map_err(|error| error.to_string())
            }
        });
    let core_task = tokio::spawn(async move { core.shutdown().await.unwrap() });
    client.hub.base.send_modify(|base| {
        base.routes.insert(
            "proxy".into(),
            Route {
                instance: SupervisedInstance {
                    name: "proxy".into(),
                    kind: CoreKind::Proxy,
                    config: home.path().join("proxy.toml"),
                },
                pid: Some(std::process::id()),
                socket: core_socket.clone(),
            },
        );
    });
    let mut previous = 0;
    for _ in 0..2 {
        let value = client.runtime_sample("proxy").await.unwrap();
        assert_eq!(
            value["telemetry"]["dns"]["records"][0]["domain"],
            "ordinary.example"
        );
        assert_eq!(value["telemetry"]["dns_resolver"]["enabled"], true);
        let view: RuntimeView = serde_json::from_value(value).unwrap();
        let meta = view.telemetry.unwrap();
        assert!(meta.sample_sequence > previous);
        previous = meta.sample_sequence;
        assert_eq!(meta.dns.unwrap().records[0].domain, "ordinary.example");
    }
    fail.store(true, Ordering::Relaxed);
    assert!(
        format!("{:#}", client.runtime_sample("proxy").await.unwrap_err())
            .contains("sample failed"),
        "supported telemetry failures must not silently fall back to old snapshots"
    );
    control::request(&core_socket, astra_model::control::Command::Stop)
        .await
        .unwrap();
    core_task.await.unwrap();
    actor.abort();
}
