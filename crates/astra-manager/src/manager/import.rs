//! Subscription and node-bundle import preview and persistence via `astra-convert`.
use super::*;
use astra_ipc::management::v2::{ErrorCode, FileScope, ImportOutcome, ImportPreview, ImportSource};
use std::collections::BTreeMap;

const MAX_IMPORT_BYTES: u64 = 8 * 1024 * 1024;

pub(crate) fn classify_region(tag: &str) -> &'static str {
    let upper = tag.to_ascii_uppercase();
    let has_word = |needle: &str| {
        upper.split(|c: char| !c.is_ascii_alphanumeric()).any(|tok| tok == needle)
            || upper.starts_with(needle)
    };
    if tag.contains("香港") || tag.contains("🇭🇰") || has_word("HK") || upper.contains("HONG KONG") || upper.contains("HONGKONG") {
        "HK"
    } else if tag.contains("日本") || tag.contains("🇯🇵") || has_word("JP") || upper.contains("JAPAN") || upper.contains("TOKYO") || upper.contains("OSAKA") {
        "JP"
    } else if tag.contains("新加坡") || tag.contains("狮城") || tag.contains("🇸🇬") || has_word("SG") || upper.contains("SINGAPORE") {
        "SG"
    } else if tag.contains("美国") || tag.contains("🇺🇸") || has_word("US") || has_word("USA") || upper.contains("UNITED STATES") || upper.contains("LOS ANGELES") || upper.contains("SAN JOSE") || upper.contains("SEATTLE") || upper.contains("NEW YORK") {
        "US"
    } else if tag.contains("台湾") || tag.contains("🇹🇼") || has_word("TW") || upper.contains("TAIWAN") || upper.contains("TAIPEI") {
        "TW"
    } else if tag.contains("韩国") || tag.contains("🇰🇷") || has_word("KR") || upper.contains("KOREA") || upper.contains("SEOUL") {
        "KR"
    } else if tag.contains("英国") || tag.contains("🇬🇧") || has_word("UK") || has_word("GB") || upper.contains("LONDON") {
        "UK"
    } else if tag.contains("德国") || tag.contains("🇩🇪") || has_word("DE") || upper.contains("GERMANY") || upper.contains("FRANKFURT") {
        "DE"
    } else {
        "Other"
    }
}

fn load_source_raw(source: &ImportSource) -> Result<(String, Option<String>)> {
    match source {
        ImportSource::SubscriptionUrl { url } => {
            astra_convert::subscription::validate_url(url)
                .map_err(|err| crate::error::message(ErrorCode::InvalidRequest, format!("{err:#}")))?;
            let ua = astra_convert::subscription::Subscription::default().user_agent;
            let text = astra_convert::subscription::download(url, &ua)?;
            Ok((text, Some(url.clone())))
        }
        ImportSource::File { path } => {
            let meta = fs::symlink_metadata(path).map_err(|err| {
                if err.kind() == std::io::ErrorKind::NotFound {
                    crate::error::message(
                        ErrorCode::NotFound,
                        format!("Import file not found: {}", path.display()),
                    )
                } else {
                    anyhow::Error::new(err)
                }
            })?;
            anyhow::ensure!(
                !meta.file_type().is_symlink() && meta.file_type().is_file(),
                crate::error::message(
                    ErrorCode::InvalidRequest,
                    format!("Import path {} must be a regular file", path.display())
                )
            );
            let bytes = astra_platform::storage::read_bounded(path, MAX_IMPORT_BYTES)?;
            let text = String::from_utf8(bytes).map_err(|_| {
                crate::error::message(ErrorCode::InvalidRequest, "Import file must be UTF-8")
            })?;
            Ok((text, None))
        }
        ImportSource::Text { text } => {
            anyhow::ensure!(
                text.len() as u64 <= MAX_IMPORT_BYTES,
                crate::error::message(ErrorCode::InvalidRequest, "Import text exceeds 8 MiB")
            );
            Ok((text.clone(), None))
        }
    }
}

fn convert_source_to_nodes(raw: &str, remote: bool) -> Result<(String, Vec<String>)> {
    let options = astra_convert::Options {
        remote,
        ..Default::default()
    };
    match astra_convert::convert_node_group_file(raw, &options) {
        Ok(converted) => Ok((converted.nodes_toml, converted.warnings)),
        Err(convert_err) => {
            // Also tolerate direct Astra .nodes.toml documents.
            if astra_model::config::nodes::validate_nodes_text(raw).is_ok() {
                Ok((raw.to_owned(), Vec::new()))
            } else {
                Err(crate::error::message(
                    ErrorCode::InvalidRequest,
                    format!("{convert_err:#}"),
                ))
            }
        }
    }
}

fn count_invalid_from_warnings(warnings: &[String]) -> usize {
    warnings
        .iter()
        .filter(|w| w.starts_with("跳过节点 ") || w.contains("invalid") || w.contains("跳过"))
        .count()
}

pub(crate) async fn preview_import(source: ImportSource) -> Result<ImportPreview> {
    tokio::task::spawn_blocking(move || {
        let remote = matches!(source, ImportSource::SubscriptionUrl { .. });
        let (raw, _url) = load_source_raw(&source)?;
        let (nodes_toml, warnings) = convert_source_to_nodes(&raw, remote)?;
        let parsed = astra_model::config::nodes::validate_nodes_text(&nodes_toml)
            .map_err(|err| crate::error::message(ErrorCode::InvalidRequest, err))?;
        let mut regions: BTreeMap<String, usize> = BTreeMap::new();
        let mut sample_tags = Vec::new();
        for ob in &parsed.outbounds {
            let tag = ob.tag();
            *regions.entry(classify_region(tag).to_owned()).or_insert(0) += 1;
            if sample_tags.len() < 10 {
                sample_tags.push(tag.to_owned());
            }
        }
        let invalid_count = count_invalid_from_warnings(&warnings);
        Ok(ImportPreview {
            valid_count: parsed.outbounds.len(),
            invalid_count,
            regions,
            sample_tags,
            warnings,
        })
    })
    .await
    .map_err(anyhow::Error::from)
    .and_then(|res| res)
}

fn attach_subscription_url(nodes_toml: &str, url: &str) -> Result<String> {
    let mut doc = nodes_toml.parse::<toml_edit::DocumentMut>()?;
    if !doc.contains_key("subscription") {
        let mut sub = toml_edit::Table::new();
        sub.insert("url", toml_edit::value(url));
        doc.insert("subscription", toml_edit::Item::Table(sub));
    }
    Ok(doc.to_string())
}

impl Manager {
    pub(crate) async fn import_nodes(
        &mut self,
        name: String,
        source: ImportSource,
        activate: bool,
    ) -> Result<ImportOutcome> {
        let target_name = if name.trim().is_empty() {
            "default".to_owned()
        } else {
            name
        };
        validate_name(&target_name)?;

        let remote = matches!(source, ImportSource::SubscriptionUrl { .. });
        let (raw, sub_url) = tokio::task::spawn_blocking(move || load_source_raw(&source))
            .await
            .map_err(anyhow::Error::from)??;
        let (mut nodes_toml, warnings) = convert_source_to_nodes(&raw, remote)?;
        if let Some(url) = &sub_url {
            nodes_toml = attach_subscription_url(&nodes_toml, url)?;
        }
        anyhow::ensure!(
            nodes_toml.len() <= astra_model::config::NODES_DOCUMENT_LIMIT,
            crate::error::message(
                ErrorCode::InvalidRequest,
                "Imported nodes configuration exceeds 2 MiB"
            )
        );
        let parsed = astra_model::config::nodes::validate_nodes_text(&nodes_toml)
            .map_err(|err| crate::error::message(ErrorCode::InvalidRequest, err))?;
        let valid_count = parsed.outbounds.len();
        let invalid_count = count_invalid_from_warnings(&warnings);

        if self.registered_instance(&target_name).is_err() {
            self.create(target_name.clone()).await?;
        }
        let instance = self.instance(&target_name)?;
        let nodes_path = astra_model::config::nodes::nodes_path_for(&instance.config);
        let routing_path = ensure_routing_config(&instance.config)?;

        let effective_core = read_effective_config(&instance.config)?;
        let snapshots = nodes::overlay_bundle_node_snapshots(
            &instance.config,
            &effective_core,
            &[(nodes_path.clone(), nodes_toml.clone())],
        )?;
        nodes::validate_merged_bundle_in_memory(
            &instance.config,
            &effective_core,
            Some(&snapshots),
        )
        .map_err(|err| crate::error::message(ErrorCode::InvalidRequest, format!("{err:#}")))?;

        history::record_snapshot(
            &self.home,
            &target_name,
            &instance.config,
            &format!("Import {valid_count} nodes"),
            &[
                (FileScope::Nodes, nodes_path.clone()),
                (FileScope::Routing, routing_path.clone()),
            ],
        )?;

        let prev_nodes = nodes::read_nodes_if_exists(&nodes_path)?;
        if let Some(parent) = nodes_path.parent() {
            private_dir(parent)?;
        }
        atomic_write(&nodes_path, nodes_toml.as_bytes())?;

        // Upgrade bare empty-profile default_action = "direct" to "proxy:PROXY" when nodes exist.
        if valid_count > 0 {
            if let Ok(rt) = read_config(&routing_path) {
                if rt.trim() == "default_action = \"direct\"" {
                    let upgraded = astra_model::config::routing_template();
                    let _ = atomic_write(&routing_path, upgraded.as_bytes());
                }
            }
        }

        if self.running.contains_key(&target_name) {
            if let Err(err) = self
                .reload_or_rollback(&target_name, &instance.config, &nodes_path, prev_nodes.as_deref())
                .await
            {
                return Err(err);
            }
        }

        let mut activated = false;
        if activate {
            self.activate_profile(&target_name, false).await?;
            activated = true;
        } else {
            self.notify();
        }

        let _ = self.state.emit_event(
            None,
            "subscription_synced",
            &format!("Imported {valid_count} nodes for {target_name}"),
            Some(astra_ipc::management::v2::EventPayload::SubscriptionSynced {
                instance: target_name.clone(),
                count: valid_count,
            }),
        );
        let _ = self.state.emit_event(
            None,
            "health_changed",
            &format!("Profile {target_name} nodes updated"),
            Some(astra_ipc::management::v2::EventPayload::HealthChanged {
                instance: target_name.clone(),
            }),
        );

        let revision = crate::registry::revision(&nodes_toml);
        Ok(ImportOutcome {
            instance: target_name,
            valid_count,
            invalid_count,
            path: nodes_path,
            revision,
            activated,
            message: format!("Imported {valid_count} valid nodes ({invalid_count} skipped)"),
        })
    }
}
