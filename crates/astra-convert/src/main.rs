use anyhow::{bail, ensure, Context, Result};
use astra_convert::{subscription, Options};
use std::{
    fs::{self, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
};

const HELP: &str = "astra-convert — 转换 Clash/Mihomo YAML 或订阅为 Astra TOML

用法:
  astra-convert INPUT.yaml|URL|vless://... [选项]
  astra-convert migrate-config --kind core|manager --stdin
  astra-convert merge-legacy PROXY.toml RULE.toml -o OUT.toml [--check]
  astra-convert migrate-legacy PROXY.toml RULE.toml -o OUT.toml [--check]

转换选项:
  --subscribe URL       本地 YAML 绑定订阅 URL（URL 输入自动绑定）
  --include-config      额外导入代理组、规则、DNS 和监听配置（默认仅节点）
  --interval SECONDS    节点更新间隔，默认 3600，最小 60
  --user-agent VALUE    订阅请求 User-Agent（默认 mihomo/1.19.0）
  INPUT 为 - 时从标准输入读取
  -o, --output-dir DIR    输出目录（默认输入 YAML 所在目录；stdin 使用当前目录）
  --select GROUP=MEMBER  固定代理组成员，可重复
  --geoip-db PATH       GeoIP MMDB 或 geoip.dat 数据库路径
  --geosite-db PATH     GeoSite .dat 数据库路径
  --base-dir DIR        stdin 的本地规则集基准目录
  --strict              遇到不支持的规则/规则集即失败
  --check               仅转换检查，不写文件
  -h, --help            显示帮助

默认仅导入节点并写入 core.toml；--include-config 额外写入同目录 core.routing.toml。已有文件不会覆盖。
merge-legacy（别名 migrate-legacy）将旧版 proxy.toml 与 rule.toml 迁移为 <OUT>.toml 与 <OUT>.routing.toml。
未支持字段/协议/规则会跳过，转换摘要写入标准错误。";

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .init();
    if let Err(err) = run() {
        eprintln!("astra-convert: {}", subscription::diagnostics::error(&err));
        std::process::exit(1);
    }
}
fn run() -> Result<()> {
    let mut args = std::env::args().skip(1).peekable();
    if args.peek().is_some_and(|arg| arg == "migrate-config") {
        args.next();
        return migrate_config(args);
    }
    if matches!(
        args.peek().map(String::as_str),
        Some("merge-legacy" | "migrate-legacy")
    ) {
        args.next();
        return run_merge_legacy(args);
    }
    let mut input = None;
    let mut output: Option<PathBuf> = None;
    let mut options = Options::default();
    let mut check = false;
    let mut include_config = false;
    let mut subscribe = None;
    let mut interval = 3600;
    let mut user_agent = subscription::Subscription::default().user_agent;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                println!("{HELP}");
                return Ok(());
            }
            "--check" => check = true,
            "--include-config" => include_config = true,
            "--subscribe" => subscribe = Some(args.next().context("缺少订阅 URL")?),
            "--interval" => interval = args.next().context("缺少间隔")?.parse()?,
            "--user-agent" => user_agent = args.next().context("缺少 User-Agent")?,
            "--strict" => options.strict_rules = true,
            "--geosite-db" => {
                options.geosite_database = Some(
                    fs::canonicalize(args.next().context("缺少 GeoSite 路径")?)?
                        .to_string_lossy()
                        .into_owned(),
                );
            }
            "--geoip-db" => {
                options.geoip_database = Some(
                    fs::canonicalize(args.next().context("缺少 GeoIP 数据库路径")?)?
                        .to_string_lossy()
                        .into_owned(),
                )
            }
            "--base-dir" => {
                options.base_dir = fs::canonicalize(args.next().context("缺少规则集目录")?)?
            }
            "-o" | "--output-dir" => output = Some(args.next().context("缺少输出目录")?.into()),
            "--select" => {
                let value = args.next().context("缺少 GROUP=MEMBER")?;
                let (group, member) = value
                    .split_once('=')
                    .context("--select 需要 GROUP=MEMBER")?;
                ensure!(
                    !group.is_empty() && !member.is_empty(),
                    "代理组和成员不可为空"
                );
                ensure!(
                    options
                        .selections
                        .insert(group.into(), member.into())
                        .is_none(),
                    "代理组重复选择"
                );
            }
            "-" => {
                ensure!(input.is_none(), "只能指定一个输入文件");
                input = Some(arg);
            }
            _ if arg.starts_with('-') => bail!("未知参数 {arg}"),
            _ => {
                ensure!(input.is_none(), "只能指定一个输入文件");
                input = Some(arg);
            }
        }
    }
    let input = input.context("请指定 mihomo YAML 文件；使用 --help 查看用法")?;
    let share = astra_convert::share::is_share(&input);
    let remote = input.starts_with("https://") || input.starts_with("http://");
    if remote {
        ensure!(subscribe.is_none(), "URL 输入不可再指定 --subscribe");
        subscribe = Some(input.clone());
    }
    if let Some(url) = &subscribe {
        subscription::Subscription {
            url: url.clone(),
            interval,
            user_agent: user_agent.clone(),
            ..Default::default()
        }
        .validate()?;
    }
    let text = if share {
        input.clone()
    } else if remote {
        subscription::download(&input, &user_agent)?
    } else if input == "-" {
        let mut text = String::new();
        std::io::stdin().read_to_string(&mut text)?;
        text
    } else {
        fs::read_to_string(&input).context("无法读取输入文件")?
    };
    if options.base_dir.as_os_str().is_empty() {
        options.base_dir = if input == "-" || remote || share {
            std::env::current_dir()?
        } else {
            fs::canonicalize(&input)?
                .parent()
                .context("input has no parent")?
                .to_path_buf()
        };
    }
    let output = match output {
        Some(output) => output,
        None if input == "-" || remote || share => std::env::current_dir()?,
        None => std::path::absolute(&input)?
            .parent()
            .context("input has no parent")?
            .to_path_buf(),
    };
    let source_label = if share {
        "<node-links>".to_owned()
    } else if remote {
        "<subscription>".to_owned()
    } else if input == "-" {
        "<stdin>".to_owned()
    } else {
        std::path::absolute(&input)?.display().to_string()
    };
    options.remote = remote;
    let nodes_only = share || astra_convert::share::is_share(&text) || !include_config;
    let subscription_input = subscribe.is_some();
    let mut result = if share || astra_convert::share::is_share(&text) {
        astra_convert::share::convert_links(&text, &options)
    } else if nodes_only {
        subscription::convert_nodes(&text, &options, &user_agent, false)
    } else {
        subscription::convert_clash(&text, &options, &user_agent)
    }
    .with_context(|| format!("输入 {source_label}"))?;
    if let Some(url) = subscribe {
        ensure!(result.nodes > 0, "订阅无可用节点");
        let mut core: toml::Table = toml::from_str(&result.core)?;
        let settings = subscription::Subscription {
            url,
            interval,
            user_agent,
            import_groups: include_config,
            proxy: "PROXY".into(),
            managed_nodes: core["outbounds"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|v| v["tag"].as_str().map(str::to_owned))
                .collect(),
            managed_groups: if nodes_only {
                vec![]
            } else {
                core["proxy_groups"]
                    .as_table()
                    .unwrap()
                    .keys()
                    .cloned()
                    .collect()
            },
        };
        core.insert(
            "subscriptions".into(),
            toml::Value::Table(
                [("primary".into(), toml::Value::try_from(settings)?)]
                    .into_iter()
                    .collect(),
            ),
        );
        subscription::prepare_groups(&mut core)?;
        result.core = toml::to_string_pretty(&core)?;
    }
    eprintln!("── {source_label} ──");
    for warning in &result.warnings {
        if subscription_input {
            eprintln!(
                "提示: {}",
                subscription::diagnostics::error(&anyhow::anyhow!(warning.clone()))
            );
        } else {
            eprintln!("提示: {warning}");
        }
    }
    if !check {
        fs::create_dir_all(&output).context("无法创建输出目录")?;
        let core_path = output.join("core.toml");
        if nodes_only {
            write_single(&core_path, &result.core)?;
            eprintln!(
                "已写入 {}（仅导入节点；未导入源配置的组、规则、DNS 和监听设置）",
                core_path.display()
            );
        } else {
            let routing_path = astra_model::config::routing::routing_path_for(&core_path);
            write_pair(&core_path, &result.core, &routing_path, &result.routing)?;
            eprintln!(
                "已写入 {} 与 {}",
                core_path.display(),
                routing_path.display()
            );
        }
    }
    eprintln!(
        "转换{}：{} 个节点，{} 条规则，{} 条提示",
        if check { "检查通过" } else { "完成" },
        result.nodes,
        result.rule_count,
        result.warnings.len()
    );
    Ok(())
}

fn migrate_config(mut args: impl Iterator<Item = String>) -> Result<()> {
    let mut kind = None;
    let mut stdin = false;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--kind" if kind.is_none() => {
                let value = args.next().context("missing --kind core|manager")?;
                ensure!(
                    matches!(value.as_str(), "core" | "manager"),
                    "expected --kind core|manager"
                );
                kind = Some(value);
            }
            "--stdin" if !stdin => stdin = true,
            "-h" | "--help" => {
                println!("astra-convert migrate-config --kind core|manager --stdin");
                return Ok(());
            }
            _ => bail!("expected migrate-config --kind core|manager --stdin"),
        }
    }
    let kind = kind.context("missing --kind core|manager")?;
    ensure!(stdin, "migrate-config requires --stdin");
    const LIMIT: usize = astra_model::config::DOCUMENT_LIMIT;
    let mut source = String::new();
    std::io::stdin()
        .lock()
        .take(LIMIT as u64 + 1)
        .read_to_string(&mut source)
        .map_err(|_| anyhow::anyhow!("cannot read UTF-8 configuration"))?;
    ensure!(source.len() <= LIMIT, "configuration exceeds 1 MiB");
    let mut doc: toml_edit::DocumentMut = source.parse().map_err(|err: toml_edit::TomlError| {
        // A TOML diagnostic can contain the profile's credentials or other raw input.
        match err.span() {
            Some(range) => anyhow::anyhow!("invalid TOML at bytes {}..{}", range.start, range.end),
            None => anyhow::anyhow!("invalid TOML configuration"),
        }
    })?;
    let changed = if kind == "core" {
        astra_convert::normalize_core_fields(&mut doc)?
    } else {
        astra_convert::normalize_manager_fields(&mut doc)?
    };
    let output = if changed { doc.to_string() } else { source };
    ensure!(
        output.len() <= LIMIT,
        "migrated configuration exceeds 1 MiB"
    );
    std::io::stdout().lock().write_all(output.as_bytes())?;
    Ok(())
}

fn run_merge_legacy(mut args: impl Iterator<Item = String>) -> Result<()> {
    let mut proxy_path: Option<PathBuf> = None;
    let mut rule_path: Option<PathBuf> = None;
    let mut output: Option<PathBuf> = None;
    let mut check = false;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                println!("{HELP}");
                return Ok(());
            }
            "--check" => check = true,
            "-o" | "--output" => output = Some(args.next().context("缺少输出文件路径")?.into()),
            _ if arg.starts_with('-') => bail!("未知参数 {arg}"),
            _ => {
                if proxy_path.is_none() {
                    proxy_path = Some(arg.into());
                } else if rule_path.is_none() {
                    rule_path = Some(arg.into());
                } else {
                    bail!("merge-legacy 仅接受 <proxy.toml> 和 <rule.toml> 两个输入文件");
                }
            }
        }
    }
    let proxy_path = proxy_path.context("请指定 <proxy.toml> 输入文件")?;
    let rule_path = rule_path.context("请指定 <rule.toml> 输入文件")?;
    ensure!(
        check || output.is_some(),
        "请使用 -o <OUT.toml> 指定输出路径（或使用 --check 仅检查）"
    );
    let proxy_toml = fs::read_to_string(&proxy_path)
        .with_context(|| format!("无法读取 {}", proxy_path.display()))?;
    let rule_toml = fs::read_to_string(&rule_path)
        .with_context(|| format!("无法读取 {}", rule_path.display()))?;
    let (core_out, routing_out) = astra_convert::merge_legacy(&proxy_toml, &rule_toml)?;
    if let Some(out) = output.filter(|_| !check) {
        if let Some(parent) = out.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(parent).context("无法创建输出目录")?;
        }
        let routing_path = astra_model::config::routing::routing_path_for(&out);
        write_pair(&out, &core_out, &routing_path, &routing_out)?;
        eprintln!("已迁移写入 {} 与 {}", out.display(), routing_path.display());
    } else {
        eprintln!("merge-legacy 检查通过");
    }
    Ok(())
}

fn write_single(path: &Path, text: &str) -> Result<()> {
    let mut file = create(path)?;
    let written = (|| -> Result<()> {
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        Ok(())
    })();
    drop(file);
    if written.is_err() {
        let _ = fs::remove_file(path);
    }
    written
}

fn write_pair(first: &Path, first_text: &str, second: &Path, second_text: &str) -> Result<()> {
    let mut first_file = create(first)?;
    let mut second_file = match create(second) {
        Ok(file) => file,
        Err(err) => {
            drop(first_file);
            let _ = fs::remove_file(first);
            return Err(err);
        }
    };
    let written = (|| -> Result<()> {
        first_file.write_all(first_text.as_bytes())?;
        first_file.sync_all()?;
        second_file.write_all(second_text.as_bytes())?;
        second_file.sync_all()?;
        Ok(())
    })();
    drop(first_file);
    drop(second_file);
    if written.is_err() {
        let _ = fs::remove_file(first);
        let _ = fs::remove_file(second);
    }
    written
}

fn create(path: &Path) -> Result<std::fs::File> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
        .open(path)
        .with_context(|| format!("无法创建 {}（已有文件不会覆盖）", path.display()))
}
