//! Exercise `--network-diagnostics-stream`: isolated probes must not load
//! unrelated profile state or write to the runtime directory.
use astra_model::nettool::{DetailedRequest, Egress, Event, Probe, Request};
use std::{path::PathBuf, process::Stdio, time::Duration};
use tokio::{io::AsyncWriteExt, net::TcpListener, process::Command};

struct Directory(PathBuf);
impl Directory {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("astra-nettool-env-{}", uuid::Uuid::new_v4()));
        astra_platform::storage::private_dir(&root).unwrap();
        Self(root)
    }
}
impl Drop for Directory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn main() {
    if std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == "--network-diagnostics-stream")
    {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        if let Err(error) = runtime.block_on(astra_manager::run()) {
            eprintln!("{error:#}");
            std::process::exit(1);
        }
        return;
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    let test_name = "detailed_diagnostics_entrypoint_ignores_unrelated_broken_profiles";
    if args.iter().any(|arg| arg == "--list") {
        println!("{test_name}: test");
        return;
    }
    let filters: Vec<&str> = args
        .iter()
        .map(String::as_str)
        .filter(|arg| !arg.starts_with('-'))
        .collect();
    let exact = args.iter().any(|arg| arg == "--exact");
    let matched = filters.is_empty()
        || filters.iter().any(|filter| {
            if exact {
                *filter == test_name
            } else {
                test_name.contains(filter)
            }
        });
    if !matched {
        return;
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(detailed_diagnostics_entrypoint_ignores_unrelated_broken_profiles());
}

async fn detailed_diagnostics_entrypoint_ignores_unrelated_broken_profiles() {
    let root = Directory::new();
    let profile = root.0.join("broken.toml");
    let source = "THIS_IS_NOT_A_PROXY_CONFIGURATION";
    std::fs::write(&profile, source).unwrap();
    let runtime = root.0.join("runtime");
    astra_platform::storage::private_dir(&runtime).unwrap();
    let sentinel = runtime.join("retained.cache");
    std::fs::write(&sentinel, "original state").unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .env("ASTRA_RUNTIME_DIR", &runtime)
        .arg("--network-diagnostics-stream")
        .arg(&profile)
        .kill_on_drop(true)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().unwrap();
    let request = DetailedRequest::from(Request {
        config: String::new(),
        egress: Egress::System,
        probe: Probe::Tcp {
            host: "127.0.0.1".into(),
            port: address.port(),
        },
        count: 1,
        interval_ms: 0,
        timeout_ms: 1000,
    });
    child
        .stdin
        .take()
        .unwrap()
        .write_all(&serde_json::to_vec(&request).unwrap())
        .await
        .unwrap();
    let output = tokio::time::timeout(Duration::from_secs(10), child.wait_with_output())
        .await
        .unwrap()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    tokio::time::timeout(Duration::from_secs(1), listener.accept())
        .await
        .unwrap()
        .unwrap();
    let events: Vec<Event> = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert!(events
        .iter()
        .any(|event| matches!(event, Event::Summary(summary) if summary.received == 1)));
    assert!(matches!(events.last(), Some(Event::Done)));
    assert_eq!(std::fs::read_to_string(&profile).unwrap(), source);
    assert_eq!(
        std::fs::read_to_string(&sentinel).unwrap(),
        "original state"
    );
    assert_eq!(std::fs::read_dir(&runtime).unwrap().count(), 1);
}
