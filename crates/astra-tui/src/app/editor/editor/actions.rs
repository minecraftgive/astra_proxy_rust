//! Semantic editor actions.
use super::*;
impl Editor {
    pub fn rename_selected(&mut self) -> Result<()> {
        let doc = self.document()?;
        let selected = self.visible_rows(&doc).get(self.form.selected).cloned();

        if let Some(FlatRow::Node { index, .. }) = selected.as_ref() {
            return self.open_field(
                vec![Part::Key("outbounds".into()), Part::Index(*index)],
                "tag",
            );
        }
        if let Some(name) = selected
            .as_ref()
            .and_then(|r| proxy_group_name(&r.path()).map(str::to_owned))
        {
            self.form.path = vec![Part::Key("proxy_groups".into())];
            let forbidden = if self.scope == super::EditorScope::Nodes {
                astra_model::groups::builtin(&name)
            } else {
                astra_model::groups::reserved(&name)
            };
            anyhow::ensure!(
                !forbidden,
                t("Built-in groups PROXY, DIRECT and REJECT cannot be renamed or deleted")
            );
            self.form.rename_proxy_group = Some(name.clone());
            self.form.mode = Mode::Header(TextInput::new(name));
            return Ok(());
        }
        if let Some(name) = selected
            .as_ref()
            .and_then(|row| rule_set_name(&row.path()).map(str::to_owned))
        {
            self.form.path = vec![Part::Key("rule_sets".into())];
            self.form.rename_rule_set = Some(name.clone());
            self.form.mode = Mode::Header(TextInput::new(name));
        }

        Ok(())
    }
    pub fn toggle_rule_set(&mut self) -> Result<()> {
        let doc = self.document()?;
        let selected = self.visible_rows(&doc).get(self.form.selected).cloned();

        if let Some(name) = selected
            .as_ref()
            .and_then(|row| rule_set_name(&row.path()).map(str::to_owned))
        {
            let mut doc = self.document()?;
            let path = vec![Part::Key("rule_sets".into()), Part::Key(name)];
            let table = table_at_mut(doc.as_table_mut(), &path)?;
            let enabled = table.get("enabled").and_then(Item::as_bool).unwrap_or(true);
            table.insert("enabled", value(!enabled));
            self.update(doc);
        }

        Ok(())
    }
    pub fn new_entry(&mut self) -> Result<()> {
        let doc = self.document()?;
        let selected = self.visible_rows(&doc).get(self.form.selected).cloned();

        let path = selected.as_ref().map(FlatRow::path).unwrap_or_default();
        if self.scope == super::EditorScope::Nodes
            && path.first() == Some(&Part::Key("subscription".into()))
        {
            let mut doc = doc;
            let sub_path = vec![Part::Key("subscription".into())];
            if doc.get("subscription").is_none() {
                let mut sub = Table::new();
                sub["url"] = value("");
                sub["interval"] = value(3600);
                doc.insert("subscription", Item::Table(sub));
                self.update(doc);
            }
            return self.open_field(sub_path, "url");
        }
        if path.first() == Some(&Part::Key("subscriptions".into())) {
            self.form.path = vec![Part::Key("subscriptions".into())];
            self.form.mode = Mode::Header(TextInput::default());
            return Ok(());
        }
        if path.first() == Some(&Part::Key("proxy_groups".into())) {
            self.form.path = vec![Part::Key("proxy_groups".into())];
            self.form.mode = Mode::Header(TextInput::default());
            return Ok(());
        }
        if path
            .iter()
            .any(|part| matches!(part,Part::Key(key) if key=="rule_sets"))
        {
            self.form.path = vec![Part::Key("rule_sets".into())];
            self.form.mode = Mode::Header(TextInput::default());
        } else if last_key(&path) == Some("headers") {
            self.form.path = path;
            self.form.mode = Mode::Header(TextInput::default());
        } else if self.kind == Some(CoreKind::Server) {
            if let Some(pos) = path.iter().position(|p| p == &Part::Key("users".into())) {
                self.form.path = path[..=pos].to_vec();
                let next = collection(&doc, &self.form.path).map_or(0, |a| a.len()) + 1;
                let mut table = Table::new();
                table["name"] = value(format!("user-{next}"));
                table["password"] = value("change-me");
                self.append(table)?;
            } else {
                self.form.path = vec![Part::Key("listeners".into())];
                let next = collection(&doc, &self.form.path).map_or(0, |a| a.len()) + 1;
                let mut table = Table::new();
                table["tag"] = value(format!("listener-{next}"));
                table["protocol"] = value("socks5");
                table["listen"] = value("127.0.0.1:1080");
                self.append(table)?;
            }
        } else if self.scope == super::EditorScope::Routing {
            if !self.form.expanded_collections.iter().any(|k| k == "rules") {
                self.form.expanded_collections.push("rules".into());
            }
            self.form.path = vec![Part::Key("rules".into())];
            let mut table = Table::new();
            table["kind"] = value("domain_suffix");
            table["value"] = value("example.com");
            table["action"] = value("direct");
            let before = match selected {
                Some(FlatRow::RuleGroup { start, .. }) => Some(start),
                _ => item_index(&path).map(|(_, index)| index),
            };
            self.insert_entry(table, before)?;
        } else if self.scope == super::EditorScope::Nodes {
            self.form.path = vec![Part::Key("outbounds".into())];
            self.form.mode = Mode::NewOutbound(0);
        } else if self.is_core(&doc) {
            if path.first() == Some(&Part::Key("outbounds".into()))
                || self.form.path == vec![Part::Key("outbounds".into())]
            {
                self.form.path = vec![Part::Key("outbounds".into())];
                self.form.mode = Mode::NewOutbound(0);
            } else {
                self.notice = Some(t("Manage nodes on the Nodes page").into());
            }
        }

        Ok(())
    }
    pub fn delete_selected(&mut self) -> Result<()> {
        let doc = self.document()?;
        let selected = self.visible_rows(&doc).get(self.form.selected).cloned();

        match selected {
            Some(FlatRow::Field { path, spec, .. }) => {
                anyhow::ensure!(!spec.required, t("必填项不能删除，请按 Enter 修改"));
                // DIRECT/REJECT have no dynamic members to fall back on.
                anyhow::ensure!(
                    !(spec.key == "members"
                        && proxy_group_name(&path).is_some_and(astra_model::groups::builtin)),
                    t("Choose at least one group member")
                );
                self.form.path = path;
                self.form.mode = Mode::Delete {
                    key: Some(spec.key),
                    index: None,
                };
            }
            Some(FlatRow::Node { index, .. }) => {
                if let Some(tag) = collection(&doc, &[Part::Key("outbounds".into())])
                    .and_then(|a| a.get(index))
                    .and_then(|node| node.get("tag"))
                    .and_then(Item::as_str)
                {
                    anyhow::ensure!(!proxy_references(&doc, tag), t("Proxy target is referenced; change its groups or default before deleting"));
                }
                self.form.path = vec![Part::Key("outbounds".into())];
                self.form.mode = Mode::Delete {
                    key: None,
                    index: Some(index),
                };
            }
            Some(FlatRow::Rule { index, .. }) => {
                self.form.path = vec![Part::Key("rules".into())];
                self.form.mode = Mode::Delete {
                    key: None,
                    index: Some(index),
                };
            }
            Some(FlatRow::Section { mut path, .. } | FlatRow::Collection { mut path, .. }) => {
                if let Some(&Part::Index(index)) = path.last() {
                    let parent = &path[..path.len() - 1];
                    if matches!(last_key(parent), Some("listeners" | "users")) {
                        self.form.path = parent.to_vec();
                        self.form.mode = Mode::Delete {
                            key: None,
                            index: Some(index),
                        };
                    }
                } else {
                    if let Some(name) = proxy_group_name(&path) {
                        let forbidden = if self.scope == super::EditorScope::Nodes {
                            astra_model::groups::builtin(name)
                        } else {
                            astra_model::groups::reserved(name)
                        };
                        anyhow::ensure!(
                            !forbidden,
                            t("Built-in groups PROXY, DIRECT and REJECT cannot be renamed or deleted")
                        );
                        anyhow::ensure!(!proxy_references(&doc, name), t("Proxy target is referenced; change its groups or default before deleting"));
                    }
                    if path == vec![Part::Key("proxy_groups".into())] {
                        anyhow::ensure!(
                            self.scope == super::EditorScope::Nodes,
                            t("Built-in groups PROXY, DIRECT and REJECT cannot be renamed or deleted")
                        );
                        anyhow::ensure!(
                            !doc.get("proxy_groups")
                                .and_then(Item::as_table_like)
                                .is_some_and(|groups| groups
                                    .iter()
                                    .any(|(name, _)| proxy_references(&doc, name))),
                            t("Proxy target is referenced; change its groups or default before deleting")
                        );
                    }
                    if path == vec![Part::Key("outbounds".into())] {
                        anyhow::ensure!(!collection(&doc, &path).is_some_and(|nodes| nodes.iter().filter_map(|n| n.get("tag").and_then(Item::as_str)).any(|tag| proxy_references(&doc, tag))), t("Proxy target is referenced; change its groups or default before deleting"));
                    }
                    if let Some(name) = rule_set_name(&path) {
                        anyhow::ensure!(
                            rule_set_references(&doc, Some(name)) == 0,
                            t("Rule set is referenced; change its rules before deleting")
                        );
                    } else if last_key(&path) == Some("rule_sets") {
                        anyhow::ensure!(
                            rule_set_references(&doc, None) == 0,
                            t("Rule set is referenced; change its rules before deleting")
                        );
                    }
                    if let Some(Part::Key(key)) = path.pop() {
                        self.form.path = path;
                        self.form.mode = Mode::Delete {
                            key: Some(key),
                            index: None,
                        };
                    }
                }
            }
            _ => {}
        }
        // Deleting is immediate; undo replaces the old confirmation step.
        if matches!(self.form.mode, Mode::Delete { .. }) {
            let result = self.confirm_delete();
            if result.is_err() {
                self.cancel_input();
            }
            result?;
        }

        Ok(())
    }
    pub fn mark_selected(&mut self, all: bool) -> Result<()> {
        let doc = self.document()?;
        let selected = self.visible_rows(&doc).get(self.form.selected).cloned();
        let path = selected.as_ref().map(FlatRow::path).unwrap_or_default();
        if matches!(selected, Some(FlatRow::Node { .. })) {
            self.form.marked_rules.clear();
            if all {
                let nodes = collection(&doc, &[Part::Key("outbounds".into())])
                    .context(t("Select a node to export"))?;
                let tags: Vec<String> = nodes
                    .iter()
                    .map(|node| {
                        node.get("tag")
                            .and_then(Item::as_str)
                            .map(str::to_owned)
                            .context(t("Selected node has no tag"))
                    })
                    .collect::<Result<_>>()?;
                if tags.len() == self.form.marked_nodes.len()
                    && tags.iter().all(|tag| self.form.marked_nodes.contains(tag))
                {
                    self.form.marked_nodes.clear();
                } else {
                    self.form.marked_nodes = tags;
                }
            } else {
                let tag = self.selected_node_tag()?;
                if self.form.marked_nodes.contains(&tag) {
                    self.form.marked_nodes.retain(|marked| *marked != tag);
                } else {
                    self.form.marked_nodes.push(tag);
                }
            }
        } else if let Some(("rules", index)) = item_index(&path) {
            self.form.marked_nodes.clear();
            if all {
                let count = collection(&doc, &[Part::Key("rules".into())]).map_or(0, |a| a.len());
                if self.form.marked_rules.len() == count {
                    self.form.marked_rules.clear();
                } else {
                    self.form.marked_rules = (0..count).collect();
                }
            } else if self.form.marked_rules.contains(&index) {
                self.form.marked_rules.retain(|i| *i != index);
            } else {
                self.form.marked_rules.push(index);
            }
        }
        Ok(())
    }
    pub fn move_selected(&mut self, down: bool) -> Result<()> {
        let mut doc = self.document()?;
        let rows = self.visible_rows(&doc);
        let path = rows
            .get(self.form.selected)
            .map(FlatRow::path)
            .unwrap_or_default();
        let (kind, index) = item_index(&path).context(t("请先选择要调整顺序的规则或节点"))?;
        if kind == "rules" {
            return self.move_rules(doc, index, if down { RuleMove::Down } else { RuleMove::Up });
        }
        let array_path = collection_path(kind);
        let array = collection_mut(&mut doc, &array_path)?;
        let next = if !down {
            index.saturating_sub(1)
        } else {
            (index + 1).min(array.len().saturating_sub(1))
        };
        if index == next {
            return Ok(());
        }
        let mut tables: Vec<Table> = std::mem::take(array).into_iter().collect();
        tables.swap(index, next);
        *array = tables.into_iter().collect();
        for expanded in &mut self.form.expanded_nodes {
            if *expanded == index {
                *expanded = next;
            } else if *expanded == next {
                *expanded = index;
            }
        }
        self.focus_item(&doc, kind, next);
        self.update(doc);
        Ok(())
    }
    pub fn commit_header(&mut self) -> Result<()> {
        let Mode::Header(input) = &self.form.mode else {
            return Ok(());
        };
        let key = input.text.trim().to_owned();
        if last_key(&self.form.path) == Some("process_bindings") {
            let mut doc = self.document()?;
            let bindings = table_at_mut(doc.as_table_mut(), &self.form.path)?;
            anyhow::ensure!(
                !key.is_empty() && !bindings.contains_key(&key),
                "请输入新的可执行文件绝对路径"
            );
            let mut entry = Table::new();
            entry["kind"] = value("block");
            bindings.insert(&key, Item::Table(entry));
            self.update(doc);
            self.cancel_input();
            self.form.path.push(Part::Key(key));
            self.focus_field(&self.document()?, &self.form.path.clone(), "kind");
            return Ok(());
        }
        if last_key(&self.form.path) == Some("subscriptions") {
            anyhow::ensure!(
                !key.is_empty() && key.len() <= 64,
                t("Enter a subscription name")
            );
            let mut doc = self.document()?;
            let table = table_at_mut(doc.as_table_mut(), &self.form.path)?;
            anyhow::ensure!(
                table.get(&key).is_none(),
                t("Subscription name already exists")
            );
            let mut source = Table::new();
            source["url"] = value("");
            source["interval"] = value(3600);
            table.insert(&key, Item::Table(source));
            let mut data: toml::Table = toml::from_str(&doc.to_string())?;
            astra_convert::subscription::prepare_groups(&mut data)?;
            let groups = data.get("proxy_groups").and_then(|v| v.as_table()).unwrap();
            for (name, group) in groups.iter().filter(|(_, g)| {
                g.get("subscription").and_then(|v| v.as_str()) == Some(key.as_str())
            }) {
                let snippet: DocumentMut = toml::to_string(group)?.parse()?;
                table_at_mut(doc.as_table_mut(), &[Part::Key("proxy_groups".into())])?
                    .insert(name, Item::Table(snippet.as_table().clone()));
            }
            self.update(doc);
            self.cancel_input();
            self.form.path.push(Part::Key(key));
            self.focus_field(&self.document()?, &self.form.path.clone(), "url");
            self.enter(false)?;
            return Ok(());
        }
        if last_key(&self.form.path) == Some("proxy_groups") {
            let disallowed = if self.scope == super::EditorScope::Nodes {
                astra_model::groups::builtin(&key)
            } else {
                astra_model::groups::reserved(&key)
            };
            anyhow::ensure!(
                !key.is_empty()
                    && key.len() <= 64
                    && !key.chars().any(char::is_control)
                    && !disallowed,
                t("Enter a proxy group name")
            );
            let mut doc = self.document()?;
            let previous = self.form.rename_proxy_group.clone();
            let creating = previous.is_none();
            let exists_in_doc = if self.scope == super::EditorScope::Nodes {
                doc_outbound_tags(&doc).contains(&key)
                    || doc
                        .get("proxy_groups")
                        .and_then(Item::as_table_like)
                        .is_some_and(|groups| groups.contains_key(&key))
            } else {
                proxy_targets(&doc).contains(&key)
            };
            anyhow::ensure!(
                previous.as_deref() == Some(&key)
                    || (!exists_in_doc && !self.other_node_tags.contains(&key)),
                t("Proxy target name already exists")
            );
            let groups = table_at_mut(doc.as_table_mut(), &self.form.path)?;
            if let Some(previous) = previous {
                let group = groups.remove(&previous).context(t("Proxy groups"))?;
                groups.insert(&key, group);
                rename_proxy_references(&mut doc, &previous, &key);
                self.form
                    .expanded_proxy_groups
                    .retain(|name| name != &previous);
            } else {
                let mut group = Table::new();
                group["mode"] = value("select");
                group["members"] = value(toml_edit::Array::new());
                groups.insert(&key, Item::Table(group));
            }
            self.update(doc);
            self.cancel_input();
            self.form.path.push(Part::Key(key));
            self.focus_field(&self.document()?, &self.form.path.clone(), "members");
            if creating {
                self.enter(false)?;
            }
            return Ok(());
        }
        if last_key(&self.form.path) == Some("rule_sets") {
            anyhow::ensure!(
                !key.is_empty() && key.len() <= 128 && !key.chars().any(char::is_control),
                t("请输入规则集名称")
            );
            if let Some(previous) = self.form.rename_rule_set.clone() {
                self.rename_rule_set(&previous, &key)?;
                self.cancel_input();
                return Ok(());
            }
            let mut doc = self.document()?;
            let table = table_at_mut(doc.as_table_mut(), &self.form.path)?;
            anyhow::ensure!(table.get(&key).is_none(), t("规则集名称已存在"));
            let mut source = Table::new();
            source["behavior"] = value("domain");
            source["format"] = value("yaml");
            source["payload"] = value(toml_edit::Array::new());
            table.insert(&key, Item::Table(source));
            self.update(doc);
            self.form.path.push(Part::Key(key));
            self.form.mode = Mode::Browse;
            self.focus_field(&self.document()?, &self.form.path.clone(), "payload");
            return Ok(());
        }

        anyhow::ensure!(
            !key.is_empty()
                && key
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b)),
            t("请输入有效的 HTTP 请求头名称")
        );
        let mut doc = self.document()?;
        let table = table_at_mut(doc.as_table_mut(), &self.form.path)?;
        anyhow::ensure!(table.get(&key).is_none(), t("该请求头已存在"));
        table.insert(&key, value(""));
        self.update(doc);
        let path = self.form.path.clone();
        let doc = self.document()?;
        self.focus_field(&doc, &path, &key);
        self.form.mode = Mode::Field {
            key,
            input: TextInput::new(String::new()),
            reveal: false,
            error: None,
        };
        Ok(())
    }
    pub fn create_outbound(&mut self, selected: usize) -> Result<()> {
        let kind = [
            "socks5",
            "http",
            "native:vless",
            "native:vmess",
            "native:shadowsocks",
            "native:trojan",
            "native:hysteria2",
            "native:tuic",
        ][selected.min(OUTBOUND_KINDS.len() - 1)];
        self.append(outbound_template(kind, "edge"))?;
        Ok(())
    }
    pub fn set_members(&mut self, chosen: Vec<String>) -> Result<()> {
        let dynamic = table_at(self.document()?.as_table(), &self.form.path).is_some_and(|group| {
            ["include_all", "include_all_groups"]
                .iter()
                .any(|key| group.get(key).and_then(Item::as_bool) == Some(true))
        }) || (self.scope == super::EditorScope::Nodes
            && self
                .document()
                .is_ok_and(|d| d.get("subscription").is_some()));
        anyhow::ensure!(
            !chosen.is_empty() || dynamic,
            t("Choose at least one group member")
        );

        let mut doc = self.document()?;
        let group = table_at_mut(doc.as_table_mut(), &self.form.path)?;
        group.insert(
            "members",
            value(
                chosen
                    .iter()
                    .map(String::as_str)
                    .collect::<toml_edit::Array>(),
            ),
        );
        let name = proxy_group_name(&self.form.path).unwrap();
        let extra = self.known_node_tags();
        let groups = expanded_proxy_groups_with_tags(&doc, &self.subscription_nodes, &extra)?;
        if let Some(effective) = groups.get(name) {
            if effective
                .selected
                .as_ref()
                .is_some_and(|s| astra_model::groups::member_path(&groups, name, s).is_none())
            {
                let group = table_at_mut(doc.as_table_mut(), &self.form.path)?;
                if let Some(first) = effective.members.first() {
                    group.insert("selected", value(first));
                } else {
                    group.remove("selected");
                }
            }
        }
        self.update(doc);
        self.form.mode = Mode::Browse;
        self.focus_field(&self.document()?, &self.form.path.clone(), "members");
        Ok(())
    }
    pub fn open_field(&mut self, path: Path, key: &str) -> Result<()> {
        let doc = self.document()?;
        self.form.path = path;
        self.focus_field(&doc, &self.form.path.clone(), key);
        self.enter(false)
    }
}
