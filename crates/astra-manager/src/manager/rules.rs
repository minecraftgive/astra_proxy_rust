//! Atomic routing rule mutations on `<stem>.routing.toml` via `toml_edit`.
use super::*;
use astra_ipc::management::v2::{ErrorCode, FileScope, RuleSpec, SaveOutcome};

pub(crate) enum RuleOp {
    Add {
        rule: RuleSpec,
        position: Option<usize>,
    },
    Move {
        from_index: usize,
        to_index: usize,
    },
    Update {
        index: usize,
        rule: RuleSpec,
    },
    Delete {
        index: usize,
    },
}

impl RuleOp {
    fn summary(&self) -> String {
        match self {
            Self::Add { rule, position } => format!(
                "AddRule({}={} -> {} @ {:?})",
                rule.kind, rule.value, rule.action, position
            ),
            Self::Move {
                from_index,
                to_index,
            } => format!("MoveRule({from_index} -> {to_index})"),
            Self::Update { index, rule } => format!(
                "UpdateRule(#{index}: {}={} -> {})",
                rule.kind, rule.value, rule.action
            ),
            Self::Delete { index } => format!("DeleteRule(#{index})"),
        }
    }
}

fn rule_to_table(rule: &RuleSpec) -> toml_edit::Table {
    let mut table = toml_edit::Table::new();
    table.insert("kind", toml_edit::value(rule.kind.as_str()));
    table.insert("value", toml_edit::value(rule.value.as_str()));
    table.insert("action", toml_edit::value(rule.action.as_str()));
    table
}

fn validate_rule_spec(rule: &RuleSpec) -> Result<()> {
    astra_model::config::routing::parse_action(&rule.action)
        .map_err(|err| crate::error::message(ErrorCode::InvalidRequest, err.to_string()))?;
    rule.validate_match()
        .map_err(|err| crate::error::message(ErrorCode::InvalidRequest, err.to_string()))?;
    Ok(())
}

impl Manager {
    pub(crate) async fn mutate_rule(&mut self, name: &str, op: RuleOp) -> Result<SaveOutcome> {
        let instance = self.instance(name)?;
        let routing_path = ensure_routing_config(&instance.config)?;
        let original = read_config(&routing_path)?;

        let mut doc = original
            .parse::<toml_edit::DocumentMut>()
            .map_err(|err| crate::error::message(ErrorCode::InvalidRequest, err.to_string()))?;

        let mut tables: Vec<toml_edit::Table> = match doc.get("rules") {
            None => Vec::new(),
            Some(toml_edit::Item::ArrayOfTables(arr)) => arr.iter().cloned().collect(),
            Some(toml_edit::Item::Value(toml_edit::Value::Array(arr))) => {
                let mut out = Vec::with_capacity(arr.len());
                for item in arr.iter() {
                    let inline = item.as_inline_table().ok_or_else(|| {
                        crate::error::message(
                            ErrorCode::InvalidRequest,
                            "rules array must contain rule tables",
                        )
                    })?;
                    out.push(inline.clone().into_table());
                }
                out
            }
            Some(_) => {
                return Err(crate::error::message(
                    ErrorCode::InvalidRequest,
                    "rules field in routing config must be an array of tables",
                ))
            }
        };

        match &op {
            RuleOp::Add { rule, position } => {
                validate_rule_spec(rule)?;
                let pos = position.unwrap_or(tables.len()).min(tables.len());
                tables.insert(pos, rule_to_table(rule));
            }
            RuleOp::Move {
                from_index,
                to_index,
            } => {
                if *from_index >= tables.len() || *to_index >= tables.len() {
                    return Err(crate::error::message(
                        ErrorCode::InvalidRequest,
                        format!(
                            "Rule index out of bounds (from={from_index}, to={to_index}, len={})",
                            tables.len()
                        ),
                    ));
                }
                let item = tables.remove(*from_index);
                tables.insert(*to_index, item);
            }
            RuleOp::Update { index, rule } => {
                validate_rule_spec(rule)?;
                let Some(existing) = tables.get_mut(*index) else {
                    return Err(crate::error::message(
                        ErrorCode::InvalidRequest,
                        format!("Rule index {index} out of bounds (len={})", tables.len()),
                    ));
                };
                existing.insert("kind", toml_edit::value(rule.kind.as_str()));
                existing.insert("value", toml_edit::value(rule.value.as_str()));
                existing.insert("action", toml_edit::value(rule.action.as_str()));
            }
            RuleOp::Delete { index } => {
                if *index >= tables.len() {
                    return Err(crate::error::message(
                        ErrorCode::InvalidRequest,
                        format!("Rule index {index} out of bounds (len={})", tables.len()),
                    ));
                }
                tables.remove(*index);
            }
        }

        if tables.is_empty() {
            doc.remove("rules");
        } else {
            let mut arr = toml_edit::ArrayOfTables::new();
            for table in tables {
                arr.push(table);
            }
            doc.insert("rules", toml_edit::Item::ArrayOfTables(arr));
        }

        let new_text = doc.to_string();
        anyhow::ensure!(
            new_text.len() <= CONFIG_LIMIT,
            crate::error::message(ErrorCode::InvalidRequest, "Routing config exceeds 480 KiB")
        );

        astra_model::config::validate_routing_text(&new_text)
            .map_err(|err| crate::error::message(ErrorCode::InvalidRequest, format!("{err:#}")))?;

        // Validate rule actions against merged profile outbounds and groups in memory.
        if let Ok(effective_core) = read_effective_config(&instance.config) {
            if let Ok(proxy_cfg) =
                toml::from_str::<astra_model::config::proxy::ProxyConfig>(&effective_core)
            {
                let mut outbounds = proxy_cfg.outbounds;
                let mut groups = proxy_cfg.proxy_groups;
                let snapshots = nodes::collect_node_snapshots_best_effort(&instance.config, &effective_core);
                for snap in snapshots {
                    if let Ok(nc) = toml::from_str::<astra_model::config::nodes::NodesConfig>(&snap.text) {
                        outbounds.extend(nc.outbounds);
                        for (k, v) in nc.proxy_groups {
                            groups.entry(k).or_insert(v);
                        }
                    }
                }
                let parsed_routing: astra_model::config::routing::RoutingConfig =
                    toml::from_str(&new_text)?;
                parsed_routing
                    .validate_actions(&outbounds, &groups)
                    .map_err(|err| {
                        crate::error::message(ErrorCode::InvalidRequest, format!("{err:#}"))
                    })?;
            }
        }

        let warnings = if core_binary_path(&self.bin).is_file() {
            self.validate_routing_text(&instance.config, &new_text).await?
        } else {
            String::new()
        };

        history::record_snapshot(
            &self.home,
            name,
            &instance.config,
            &op.summary(),
            &[(FileScope::Routing, routing_path.clone())],
        )?;

        let backups = self.home.join("backups");
        private_dir(&backups)?;
        atomic_write(
            &backups.join(format!("{name}.routing.toml.bak")),
            original.as_bytes(),
        )?;
        atomic_write(&routing_path, new_text.as_bytes())?;

        let mut outcome = self
            .reload_or_rollback(name, &instance.config, &routing_path, Some(&original))
            .await?;
        outcome.message.push_str(&warnings);
        let _ = self.state.emit_event(
            None,
            "health_changed",
            &format!("Routing rules updated for {name}"),
            Some(astra_ipc::management::v2::EventPayload::HealthChanged {
                instance: name.to_owned(),
            }),
        );
        Ok(outcome)
    }
}
