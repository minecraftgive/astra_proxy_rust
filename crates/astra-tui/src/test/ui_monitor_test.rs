use super::*;

fn snapshot(timestamp: u64, upload: u64) -> MonitorSnapshot {
    MonitorSnapshot {
        sampled_at_ms: timestamp.to_string(),
        instance: "proxy".into(),
        pid: Some(42),
        uptime_secs: "10".into(),
        cpu_percent: Some(12.0),
        memory_bytes: Some("4096".into()),
        virtual_memory_bytes: None,
        upload_bytes: Some(upload.to_string()),
        download_bytes: Some("0".into()),
        active_connections: Some(1),
        total_connections: Some("2".into()),
        error: None,
        internal: None,
    }
}

#[test]
fn rates_preserve_large_counters_and_reject_reset_pid_clock_and_error() {
    let old = snapshot(1000, u64::MAX - 100);
    let mut new = snapshot(2000, u64::MAX - 50);
    assert_eq!(rates(&old, &new), [Some(50.0), Some(0.0)]);
    new.upload_bytes = Some("0".into());
    assert_eq!(rates(&old, &new)[0], None);
    new.pid = Some(43);
    assert_eq!(rates(&old, &new), [None; 2]);
    new = snapshot(1000, u64::MAX - 50);
    assert_eq!(rates(&old, &new), [None; 2]);
    new.sampled_at_ms = "500".into();
    assert_eq!(rates(&old, &new), [None; 2]);
    new = snapshot(2000, u64::MAX - 50);
    new.error = Some("unavailable".into());
    assert_eq!(rates(&old, &new), [None; 2]);
}

#[test]
fn history_is_bounded_pause_resets_baseline_and_restart_clears_history() {
    let mut view = View::new("proxy".into());
    for i in 0..150 {
        view.accept(snapshot(i * 1000, i * 100));
    }
    assert_eq!(view.samples.len(), LIMIT);
    view.key(event::KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE));
    assert!(view.paused);
    assert!(view.baseline.is_none());
    view.key(event::KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE));
    view.accept(snapshot(150_000, 15_000));
    assert_eq!(view.samples.back().unwrap().rates, [None; 2]);
    let mut restarted = snapshot(151_000, 0);
    restarted.pid = Some(43);
    view.accept(restarted);
    assert_eq!(view.samples.len(), 1);
    view.key(event::KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE));
    assert!(view.samples.is_empty());
    assert!(view.baseline.is_none());
}

#[test]
fn unavailable_trend_values_are_gaps_not_zeroes() {
    assert_eq!(
        trend(&[None, Some(0.0), Some(10.0), Some(f64::NAN)], 4),
        "·▁█·"
    );
    assert_eq!(trend(&[Some(10.0)], 0), "");
}

#[test]
fn mean_duration_preserves_integer_precision_and_requires_completed_work() {
    use astra_model::monitor::{Metric, MetricKind};
    let duration = Metric {
        sampled_at_ms: None,
        name: "dns.answer.duration_us".into(),
        value: "9007199254740993".into(),
        kind: MetricKind::Counter,
        unit: "us".into(),
        description: String::new(),
    };
    let mut completed = Metric {
        sampled_at_ms: None,
        name: "dns.answer.completed".into(),
        value: "3".into(),
        kind: MetricKind::Counter,
        unit: "count".into(),
        description: String::new(),
    };
    assert_eq!(
        mean_duration_ms(&duration, &[completed.clone()]).as_deref(),
        Some("3002399751580.331 ms")
    );
    completed.value = "0".into();
    assert!(mean_duration_ms(&duration, &[completed.clone()]).is_none());
    completed.value = "invalid".into();
    assert!(mean_duration_ms(&duration, &[completed]).is_none());
    assert!(mean_duration_ms(&duration, &[]).is_none());
}

#[tokio::test]
async fn in_flight_requests_do_not_overlap_and_pause_or_drop_cancels_them() {
    let mut view = View::new("proxy".into());
    let pending = tokio::spawn(std::future::pending::<Result<MonitorSnapshot>>());
    let id = pending.id();
    let abort = pending.abort_handle();
    view.pending = Some(pending);
    assert!(!view.poll(std::path::Path::new("unused")).await);
    assert_eq!(view.pending.as_ref().unwrap().id(), id);
    view.key(event::KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE));
    tokio::task::yield_now().await;
    assert!(abort.is_finished());
    assert!(!view.poll(std::path::Path::new("unused")).await);
    assert!(view.pending.is_none());
    let pending = tokio::spawn(std::future::pending::<Result<MonitorSnapshot>>());
    let abort = pending.abort_handle();
    view.pending = Some(pending);
    drop(view);
    tokio::task::yield_now().await;
    assert!(abort.is_finished());
}

#[test]
fn monitor_renders_in_all_languages_and_small_terminals() {
    use crate::i18n::{with_language, Language};
    let mut view = View::new("proxy".into());
    let mut sample = snapshot(1000, 100);
    sample.internal = Some(astra_model::monitor::InternalSnapshot {
        epoch: "core-epoch".into(),
        metrics: vec![astra_model::monitor::Metric {
            sampled_at_ms: None,
            name: "dns.cache.hits".into(),
            value: "9007199254740993".into(),
            kind: astra_model::monitor::MetricKind::Counter,
            unit: "count".into(),
            description: "DNS 缓存命中".into(),
        }],
    });
    view.accept(sample);
    for language in [
        Language::English,
        Language::Simplified,
        Language::Traditional,
    ] {
        with_language(language, || {
            for (width, height) in [(120, 24), (60, 20), (20, 8), (8, 4)] {
                let mut terminal =
                    Terminal::new(ratatui::backend::TestBackend::new(width, height)).unwrap();
                terminal
                    .draw(|f| {
                        render(&view, f, f.area());
                    })
                    .unwrap();
                if width == 120 {
                    let content = terminal
                        .backend()
                        .buffer()
                        .content
                        .iter()
                        .map(|cell| cell.symbol())
                        .collect::<String>();
                    assert!(content.contains("dns.cache.hits"));
                    assert!(content.contains("9007199254740993"));
                }
            }
        });
    }
}

#[test]
fn shortcut_captures_input_and_preserves_the_underlying_draft() {
    let mut ui = Ui::new(Kind::Core);
    ui.page = PROFILES;
    ui.rows.push(Row {
        instance: Instance {
            name: "proxy".into(),
            kind: Kind::Core,
            config: "proxy.toml".into(),
        },
        pid: Some(42),
        state: "running".into(),
        uptime: 10,
        changed: false,
    });
    ui.editor = Some(Editor::new("proxy".into(), "auto_start=true\n".into()));
    ui.prompt(Prompt::AddName(Kind::Core));
    ui.paste_prompt("pending name");
    let editor_text = ui.editor.as_ref().unwrap().text();
    ui.key(event::KeyEvent::new(KeyCode::F(9), KeyModifiers::NONE));
    assert_eq!(ui.overlays.monitor.as_ref().unwrap().name, "proxy");
    ui.paste("must not reach the draft");
    ui.key(event::KeyEvent::new(
        KeyCode::Char('s'),
        KeyModifiers::CONTROL,
    ));
    ui.key(event::KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE));
    assert!(ui.overlays.monitor.as_ref().unwrap().paused);
    ui.key(event::KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(ui.overlays.monitor.is_none());
    assert_eq!(ui.input, "pending name");
    assert_eq!(ui.editor.as_ref().unwrap().text(), editor_text);
    ui.key(event::KeyEvent::new(KeyCode::F(9), KeyModifiers::NONE));
    ui.key(event::KeyEvent::new(KeyCode::F(2), KeyModifiers::NONE));
    assert!(ui.overlays.monitor.is_none());
    assert!(ui.palette.is_some());
}

#[test]
fn monitor_shows_local_time_two_column_wide_grid_exact_scroll_and_zh_hans() {
    use crate::i18n::{with_language, Language};
    let mut view = View::new("proxy".into());
    let mut sample = snapshot(1_700_000_000_000, 1024 * 1024);
    sample.internal = Some(astra_model::monitor::InternalSnapshot {
        epoch: "ep-7".into(),
        metrics: (0..30)
            .map(|i| astra_model::monitor::Metric {
                sampled_at_ms: None,
                name: format!("metric.item.{i:02}"),
                value: format!("{i}"),
                kind: astra_model::monitor::MetricKind::Counter,
                unit: "count".into(),
                description: format!("item {i}"),
            })
            .collect(),
    });
    view.accept(sample);
    let expected_time = chrono::DateTime::from_timestamp_millis(1_700_000_000_000)
        .unwrap()
        .with_timezone(&chrono::Local)
        .format("%H:%M:%S")
        .to_string();

    let readable = |buf: &ratatui::buffer::Buffer| {
        let mut out = String::new();
        for y in 0..buf.area.height {
            let mut x = 0;
            while x < buf.area.width {
                let sym = buf[(x, y)].symbol();
                out.push_str(sym);
                x += crate::kit::text::width(sym).max(1) as u16;
            }
            out.push('\n');
        }
        out
    };

    with_language(Language::English, || {
        // Wide (>=120): 2-column grid places PID 42 and CPU 12.0% on the same row.
        let mut wide = Terminal::new(ratatui::backend::TestBackend::new(140, 40)).unwrap();
        wide.draw(|f| {
            render(&view, f, f.area());
        })
        .unwrap();
        let buf = wide.backend().buffer();
        let pid_row = (0..40)
            .find(|&y| {
                let row: String = (0..140).map(|x| buf[(x, y)].symbol()).collect();
                row.contains("PID") && row.contains("42")
            })
            .unwrap();
        let pid_line: String = (0..140).map(|x| buf[(x, pid_row)].symbol()).collect();
        assert!(
            pid_line.contains("CPU") && pid_line.contains("12.0%"),
            "Wide monitor should put PID and CPU in 2 columns: {pid_line}"
        );
        let full = readable(buf);
        assert!(full.contains("Monitor · proxy"));
        assert!(full.contains("Now"));
        assert!(full.contains("Sampled at") && full.contains(&expected_time));
        assert!(!full.contains("Sample time (ms)"));
        assert!(full.contains("Sampling every second"));

        // Medium (80x24): 1-column grid puts PID 42 and CPU 12.0% on separate rows, and max_scroll reaches the last metric.
        let mut medium = Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
        let mut max_scroll = 0;
        medium
            .draw(|f| {
                max_scroll = render(&view, f, f.area());
            })
            .unwrap();
        assert!(max_scroll > 0);
        let buf = medium.backend().buffer();
        let pid_row = (0..24)
            .find(|&y| {
                let row: String = (0..80).map(|x| buf[(x, y)].symbol()).collect();
                row.contains("PID") && row.contains("42")
            })
            .unwrap();
        let pid_line: String = (0..80).map(|x| buf[(x, pid_row)].symbol()).collect();
        assert!(
            !pid_line.contains("CPU"),
            "Medium monitor should use 1 column: {pid_line}"
        );

        view.scroll = max_scroll;
        view.paused = true;
        medium
            .draw(|f| {
                render(&view, f, f.area());
            })
            .unwrap();
        let scrolled = readable(medium.backend().buffer());
        assert!(
            scrolled.contains("metric.item.29"),
            "max_scroll should reach final metric"
        );
        assert!(scrolled.contains("Paused"));

        // Matrix stress sizes
        for (w, h) in [(70, 24), (80, 24), (120, 36), (140, 40), (24, 8)] {
            let mut t = Terminal::new(ratatui::backend::TestBackend::new(w, h)).unwrap();
            t.draw(|f| {
                render(&view, f, f.area());
            })
            .unwrap();
        }
    });

    with_language(Language::Simplified, || {
        view.scroll = 0;
        view.paused = false;
        let mut t = Terminal::new(ratatui::backend::TestBackend::new(120, 36)).unwrap();
        t.draw(|f| {
            render(&view, f, f.area());
        })
        .unwrap();
        let text = readable(t.backend().buffer());
        for expected in [
            "监控 · proxy",
            "当前",
            "采样时间",
            "最近采样",
            "核心内部统计",
            &expected_time,
        ] {
            assert!(text.contains(expected), "missing {expected} in:\n{text}");
        }
        for forbidden in [
            "Monitor ·",
            "Sampled at",
            "Sample time",
            "Virtual memory",
            "Cumulative traffic",
            "Recent samples",
            "Sampling every second",
        ] {
            assert!(!text.contains(forbidden), "leaked {forbidden} in:\n{text}");
        }
    });
}
