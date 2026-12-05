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
  astra-convert split-nodes <core.toml> [--output-nodes <path>] [--in-place]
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

默认仅导入节点并写入 core.nodes.toml（纯 NodesConfig，不生成合成监听）；
绑定订阅（URL / --subscribe）默认写入带 [subscription] 的 core.nodes.toml（加 --include-config 时写入由 core.toml 引用的独立节点组文件）；
--include-config 写入三件套：core.toml、节点组 .nodes.toml 与 core.routing.toml。已有文件不会覆盖。
split-nodes 从现有 core.toml 提取内联 [[outbounds]] 到 .nodes.toml（默认仅打印到标准输出，加 --in-place 才修改原文件）。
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
    if args.peek().is_some_and(|arg| arg == "split-nodes") {
        args.next();
        return run_split_nodes(args);
    }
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
    let is_share = share || astra_convert::share::is_share(&text);
    let nodes_only = is_share || !include_config;
    let subscription_input = subscribe.is_some();
    if nodes_only && !subscription_input {
        let result = subscription::convert_nodes_only(&text, &options, &user_agent)
            .with_context(|| format!("输入 {source_label}"))?;
        print_warnings(&source_label, &result.warnings, false);
        if !check {
            fs::create_dir_all(&output).context("无法创建输出目录")?;
            let nodes_path = astra_model::config::nodes::nodes_path_for(&output.join("core.toml"));
            write_single(&nodes_path, &result.nodes_toml)?;
            eprintln!(
                "已写入 {}（仅导入节点；未导入源配置的组、规则、DNS 和监听设置）",
                nodes_path.display()
            );
        }
        eprintln!(
            "转换{}：{} 个节点，0 条规则，{} 条提示",
            if check { "检查通过" } else { "完成" },
            result.nodes,
            result.warnings.len()
        );
        return Ok(());
    }

    if nodes_only {
        let mut result = if is_share {
            astra_convert::share::convert_links_nodes(&text, &options)
        } else {
            subscription::convert_nodes_only(&text, &options, &user_agent)
        }
        .with_context(|| format!("输入 {source_label}"))?;
        if let Some(url) = subscribe {
            ensure!(result.nodes > 0, "订阅无可用节点");
            let mut nodes_cfg: astra_model::config::nodes::NodesConfig =
                toml::from_str(&result.nodes_toml)?;
            let managed_nodes: Vec<String> = nodes_cfg
                .outbounds
                .iter()
                .map(|o| o.tag().to_owned())
                .collect();
            nodes_cfg.subscription = Some(subscription::Subscription {
                url,
                interval,
                user_agent,
                import_groups: false,
                proxy: "PROXY".into(),
                managed_nodes,
                managed_groups: vec![],
            });
            nodes_cfg.validate_local()?;
            result.nodes_toml = toml::to_string_pretty(&nodes_cfg)?;
        }
        print_warnings(&source_label, &result.warnings, subscription_input);
        if !check {
            fs::create_dir_all(&output).context("无法创建输出目录")?;
            let nodes_path = astra_model::config::nodes::nodes_path_for(&output.join("core.toml"));
            write_single(&nodes_path, &result.nodes_toml)?;
            eprintln!(
                "已写入 {}（仅导入节点；未导入源配置的组、规则、DNS 和监听设置）",
                nodes_path.display()
            );
        }
        eprintln!(
            "转换{}：{} 个节点，0 条规则，{} 条提示",
            if check { "检查通过" } else { "完成" },
            result.nodes,
            result.warnings.len()
        );
        return Ok(());
    }

    let (mut bundle, node_count, rule_count) =
        subscription::convert_clash_parts(&text, &options, &user_agent)
            .with_context(|| format!("输入 {source_label}"))?;
    let mut sub_node_file: Option<(PathBuf, String)> = None;
    if let Some(url) = subscribe {
        ensure!(node_count > 0, "订阅无可用节点");
        let nodes_cfg: astra_model::config::nodes::NodesConfig =
            toml::from_str(&bundle.nodes_toml)?;
        let mut core_cfg: astra_model::config::proxy::ProxyConfig =
            toml::from_str(&bundle.core_toml)?;
        let managed_nodes: Vec<String> = nodes_cfg
            .outbounds
            .iter()
            .map(|o| o.tag().to_owned())
            .collect();
        let mut sub_groups = std::collections::BTreeMap::new();
        let mut managed_groups = Vec::new();
        let core_group_names: Vec<String> = core_cfg.proxy_groups.keys().cloned().collect();
        for gname in core_group_names {
            if !astra_model::groups::reserved(&gname) {
                if let Some(group) = core_cfg.proxy_groups.remove(&gname) {
                    managed_groups.push(gname.clone());
                    sub_groups.insert(gname, group);
                }
            }
        }
        let settings = subscription::Subscription {
            url: url.clone(),
            interval,
            user_agent,
            import_groups: true,
            proxy: "PROXY".into(),
            managed_nodes: managed_nodes.clone(),
            managed_groups: managed_groups.clone(),
        };
        let mut overlay_map = std::collections::BTreeMap::new();
        overlay_map.insert(
            "primary".to_owned(),
            astra_model::config::subscription::SubscriptionOverlay {
                url,
                outbounds: nodes_cfg.outbounds,
                groups: sub_groups,
                managed_nodes,
                managed_groups,
            },
        );
        let overlay =
            astra_model::config::subscription::SubscriptionOverlayCache::new(overlay_map);
        let mut core_table: toml::Table = toml::from_str(&bundle.core_toml)?;
        if let Some(groups_table) = core_table
            .get_mut("proxy_groups")
            .and_then(|v| v.as_table_mut())
        {
            groups_table.retain(|k, _| astra_model::groups::reserved(k));
        }
        core_table.insert(
            "subscriptions".into(),
            toml::Value::Table(
                [("primary".into(), toml::Value::try_from(settings)?)]
                    .into_iter()
                    .collect(),
            ),
        );
        let temp_core = toml::to_string_pretty(&core_table)?;
        let migration = subscription::migrate_subscriptions_to_node_files(
            "core",
            &temp_core,
            &std::collections::HashSet::new(),
            Some(&overlay),
        )?
        .context("订阅迁移失败")?;
        bundle.core_toml = migration.core_toml;
        let sub_file = migration
            .node_files
            .into_iter()
            .next()
            .context("缺少订阅节点组文件")?;
        sub_node_file = Some((output.join(&sub_file.file_name), sub_file.nodes_toml));
    }
    print_warnings(&source_label, &bundle.warnings, subscription_input);
    if !check {
        fs::create_dir_all(&output).context("无法创建输出目录")?;
        let core_path = output.join("core.toml");
        let (nodes_path, nodes_text) = match &sub_node_file {
            Some((path, text)) => (path.clone(), text.as_str()),
            None => (
                astra_model::config::nodes::nodes_path_for(&core_path),
                bundle.nodes_toml.as_str(),
            ),
        };
        let routing_path = astra_model::config::routing::routing_path_for(&core_path);
        write_triple(
            &core_path,
            &bundle.core_toml,
            &nodes_path,
            nodes_text,
            &routing_path,
            &bundle.routing_toml,
        )?;
        eprintln!(
            "已写入 {}、{} 与 {}",
            core_path.display(),
            nodes_path.display(),
            routing_path.display()
        );
    }
    eprintln!(
        "转换{}：{} 个节点，{} 条规则，{} 条提示",
        if check { "检查通过" } else { "完成" },
        node_count,
        rule_count,
        bundle.warnings.len()
    );
    Ok(())
}

fn print_warnings(source_label: &str, warnings: &[String], subscription_input: bool) {
    eprintln!("── {source_label} ──");
    for warning in warnings {
        if subscription_input {
            eprintln!(
                "提示: {}",
                subscription::diagnostics::error(&anyhow::anyhow!(warning.clone()))
            );
        } else {
            eprintln!("提示: {warning}");
        }
    }
}

fn run_split_nodes(mut args: impl Iterator<Item = String>) -> Result<()> {
    let mut core_path: Option<PathBuf> = None;
    let mut output_nodes: Option<PathBuf> = None;
    let mut in_place = false;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                println!(
                    "astra-convert split-nodes <core.toml> [--output-nodes <path>] [--in-place]"
                );
                return Ok(());
            }
            "--in-place" => in_place = true,
            "--output-nodes" => {
                ensure!(output_nodes.is_none(), "重复指定 --output-nodes");
                output_nodes = Some(args.next().context("缺少 --output-nodes 路径")?.into());
            }
            _ if arg.starts_with('-') => bail!("未知参数 {arg}"),
            _ => {
                ensure!(core_path.is_none(), "split-nodes 仅接受一个 <core.toml> 输入文件");
                core_path = Some(arg.into());
            }
        }
    }
    let core_path = core_path.context("请指定 <core.toml> 输入文件")?;
    let limit = astra_model::config::NODES_DOCUMENT_LIMIT;
    let mut source = String::new();
    fs::File::open(&core_path)
        .with_context(|| format!("无法读取 {}", core_path.display()))?
        .take(limit as u64 + 1)
        .read_to_string(&mut source)
        .context("无法读取 UTF-8 配置文件")?;
    ensure!(
        source.len() <= limit,
        "core configuration exceeds {} MiB",
        limit / (1024 * 1024)
    );
    let result = astra_convert::split_nodes_from_core(&source)?;
    if !in_place && output_nodes.is_none() {
        std::io::stdout()
            .lock()
            .write_all(result.nodes_toml.as_bytes())?;
        if result.extracted == 0 {
            eprintln!("未发现内联 [[outbounds]]");
        } else {
            eprintln!(
                "已提取 {} 个节点（未修改 {}）",
                result.extracted,
                core_path.display()
            );
        }
        return Ok(());
    }
    let explicit_output = output_nodes.is_some();
    let nodes_path = output_nodes
        .unwrap_or_else(|| astra_model::config::nodes::nodes_path_for(&core_path));
    if !in_place {
        if let Some(parent) = nodes_path.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(parent).context("无法创建输出目录")?;
        }
        write_single(&nodes_path, &result.nodes_toml)?;
        eprintln!(
            "已提取 {} 个节点到 {}（未修改 {}）",
            result.extracted,
            nodes_path.display(),
            core_path.display()
        );
        return Ok(());
    }
    if result.extracted == 0 && result.core_toml == source {
        if explicit_output {
            if let Some(parent) = nodes_path.parent().filter(|p| !p.as_os_str().is_empty()) {
                fs::create_dir_all(parent).context("无法创建输出目录")?;
            }
            write_single(&nodes_path, &result.nodes_toml)?;
        }
        eprintln!("未发现内联 [[outbounds]]，{} 未修改", core_path.display());
        return Ok(());
    }
    let write_nodes = result.extracted > 0 || explicit_output;
    if write_nodes {
        if let Some(parent) = nodes_path.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(parent).context("无法创建输出目录")?;
        }
        write_single(&nodes_path, &result.nodes_toml)?;
    }
    if let Err(err) = replace_atomic(&core_path, &result.core_toml) {
        if write_nodes {
            let _ = fs::remove_file(&nodes_path);
        }
        return Err(err);
    }
    if write_nodes {
        eprintln!(
            "已拆分 {} 个节点到 {}，并更新 {}",
            result.extracted,
            nodes_path.display(),
            core_path.display()
        );
    } else {
        eprintln!("已移除空 outbounds 并更新 {}", core_path.display());
    }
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

fn write_triple(
    first: &Path,
    first_text: &str,
    second: &Path,
    second_text: &str,
    third: &Path,
    third_text: &str,
) -> Result<()> {
    let mut first_file = create(first)?;
    let mut second_file = match create(second) {
        Ok(file) => file,
        Err(err) => {
            drop(first_file);
            let _ = fs::remove_file(first);
            return Err(err);
        }
    };
    let mut third_file = match create(third) {
        Ok(file) => file,
        Err(err) => {
            drop(first_file);
            drop(second_file);
            let _ = fs::remove_file(first);
            let _ = fs::remove_file(second);
            return Err(err);
        }
    };
    let written = (|| -> Result<()> {
        first_file.write_all(first_text.as_bytes())?;
        first_file.sync_all()?;
        second_file.write_all(second_text.as_bytes())?;
        second_file.sync_all()?;
        third_file.write_all(third_text.as_bytes())?;
        third_file.sync_all()?;
        Ok(())
    })();
    drop(first_file);
    drop(second_file);
    drop(third_file);
    if written.is_err() {
        let _ = fs::remove_file(first);
        let _ = fs::remove_file(second);
        let _ = fs::remove_file(third);
    }
    written
}

fn replace_atomic(path: &Path, text: &str) -> Result<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("core.toml");
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let temp = parent.join(format!(".{name}.split-tmp-{}-{nonce}", std::process::id()));
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(&temp)
        .with_context(|| format!("无法创建临时文件 {}", temp.display()))?;
    let written = (|| -> Result<()> {
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        Ok(())
    })();
    drop(file);
    if let Err(err) = written {
        let _ = fs::remove_file(&temp);
        return Err(err);
    }
    if let Ok(meta) = fs::metadata(path) {
        let _ = fs::set_permissions(&temp, meta.permissions());
    }
    if let Err(err) = fs::rename(&temp, path) {
        let _ = fs::remove_file(&temp);
        return Err(err).with_context(|| format!("无法替换 {}", path.display()));
    }
    Ok(())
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
