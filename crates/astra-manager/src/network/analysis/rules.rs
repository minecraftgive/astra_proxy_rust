use super::*;

impl Collector {
    pub(super) fn derive_rules(&mut self) {
        let mut found = vec![];
        for project in self.projects.values() {
            if let Some((policy, reference)) = &project.policy {
                if policy.matched_running {
                    if policy.certificate_verification == Some(false) {
                        found.push(finding(
                            FindingKind::CertificateVerificationDisabled,
                            vec![reference.clone()],
                            "当前生效配置明确关闭了该代理段的证书验证。".into(),
                        ));
                    }
                    if policy.encrypted == Some(false) {
                        if let Some(connected) = &project.connected {
                            found.push(finding(FindingKind::PlaintextProxySegment, vec![reference.clone(), connected.clone()], format!("当前配置与成功的实际连接共同确认 {} 代理协议层未加密；这不代表应用 TLS 已被解密。", policy.protocol)));
                        }
                    }
                }
            }
        }
        let entries: Vec<_> = self.projects.iter().collect();
        let mut comparisons = 65_536usize;
        'pairs: for (i, (left_key, left)) in entries.iter().enumerate() {
            for (right_key, right) in entries.iter().skip(i + 1) {
                if found.len() >= 128 {
                    self.incomplete = true;
                    self.collection_truncated = true;
                    break 'pairs;
                }
                if left_key.1 != right_key.1 {
                    continue;
                }
                if !self.compare_ips(left, right, &mut found, &mut comparisons) {
                    self.incomplete = true;
                    self.collection_truncated = true;
                    break 'pairs;
                }
                if self.incomplete
                    || !self.comparison
                    || left_key.1 != 1
                    || !left.complete
                    || !right.complete
                {
                    continue;
                }
                let left_signature = left.signature();
                let right_signature = right.signature();
                let (Some(left2), Some(right2)) = (
                    self.projects.get(&(left_key.0.clone(), 2)),
                    self.projects.get(&(right_key.0.clone(), 2)),
                ) else {
                    continue;
                };
                if !left2.complete
                    || !right2.complete
                    || left_signature.is_none()
                    || right_signature.is_none()
                    || left_signature != left2.signature()
                    || right_signature != right2.signature()
                {
                    continue;
                }
                'dns: for (seq, a) in &left.dns {
                    for (other_seq, b) in &right.dns {
                        if !spend(&mut comparisons) {
                            self.incomplete = true;
                            self.collection_truncated = true;
                            break 'pairs;
                        }
                        let (Some(a2), Some(b2)) = (left2.dns.get(seq), right2.dns.get(other_seq))
                        else {
                            continue;
                        };
                        let samples = [a, b, a2, b2];
                        if !samples.iter().all(|s| {
                            s.valid
                                && !s.truncated
                                && s.retained == s.expected
                                && !s.question.is_empty()
                                && s.question == a.question
                        }) {
                            continue;
                        }
                        if a.server != a2.server || b.server != b2.server {
                            continue;
                        }
                        if a.server == b.server && left_signature == right_signature {
                            continue;
                        }
                        let different = |x: &DnsSample, y: &DnsSample| {
                            x.rcode != y.rcode || x.records != y.records
                        };
                        if !different(a, b) || !different(a2, b2) {
                            continue;
                        }
                        let evidence = refs(samples.iter().flat_map(|s| s.evidence.iter()));
                        if within_window(&evidence) {
                            found.push(finding(FindingKind::DnsDifference, evidence, "同名同类型在两条对照解析路径上连续两轮结果不同，采样均在 30 秒内；已忽略 TTL 和记录排序差异。".into()));
                            break 'dns;
                        }
                    }
                }
            }
        }
        self.findings.extend(found);
    }
    fn compare_ips(
        &self,
        left: &Project,
        right: &Project,
        found: &mut Vec<Finding>,
        comparisons: &mut usize,
    ) -> bool {
        // Address observations themselves establish successful responses. A
        // failed unrelated project does not invalidate this pair's evidence.
        if left.signature().is_none() || right.signature().is_none() {
            return true;
        }
        for a in &left.ips {
            for b in &right.ips {
                if found.len() >= 128 {
                    return true;
                }
                if !spend(comparisons) {
                    return false;
                }
                if a.evidence.round != b.evidence.round {
                    continue;
                }
                if a.address.is_ipv4() != b.address.is_ipv4()
                    && a.source == b.source
                    && a.observed_path.is_some()
                    && b.observed_path.is_some()
                    && a.observed_path != b.observed_path
                {
                    found.push(finding(FindingKind::Ipv4Ipv6EgressDifference, vec![a.evidence.clone(), b.evidence.clone()], "IPv4 与 IPv6 均取得实际出口响应，且配置身份、固定成员或绑定网卡记录不同。仅地址族不同不会触发本项。".into()));
                }
            }
        }
        true
    }
}
fn spend(remaining: &mut usize) -> bool {
    if *remaining == 0 {
        false
    } else {
        *remaining -= 1;
        true
    }
}
fn refs<'a>(values: impl Iterator<Item = &'a EvidenceRef>) -> Vec<EvidenceRef> {
    let mut groups: BTreeMap<(String, u8), Vec<EvidenceRef>> = BTreeMap::new();
    for value in values {
        groups
            .entry((value.project_id.clone(), value.round))
            .or_default()
            .push(value.clone());
    }
    groups
        .into_values()
        .flat_map(|mut values| {
            values.sort_by_key(|e| e.sampled_at_ms.parse::<u128>().unwrap_or(u128::MAX));
            let first = values.first().cloned();
            let last = values.last().cloned();
            first.into_iter().chain(last)
        })
        .take(8)
        .collect()
}
fn within_window(evidence: &[EvidenceRef]) -> bool {
    let times: Option<Vec<u128>> = evidence
        .iter()
        .map(|e| e.sampled_at_ms.parse().ok())
        .collect();
    times.is_some_and(|times| {
        !times.is_empty() && times.iter().max().unwrap() - times.iter().min().unwrap() <= 30_000
    })
}
pub(super) fn finding(
    kind: FindingKind,
    evidence: Vec<EvidenceRef>,
    explanation: String,
) -> Finding {
    use FindingKind::*;
    let (confidence, severity, title, alternatives, recommendation) = match kind {
        PlaintextDns => (
            Confidence::High,
            Severity::Risk,
            "明文 DNS 暴露",
            vec!["明文链路段不等于全部解析路径；加密代理承载情况另见连接路径。"],
            "在需要保护的链路使用已验证的 DoT/DoH，并检查引导解析路径。",
        ),
        PlaintextProxySegment => (
            Confidence::High,
            Severity::Risk,
            "未加密代理段",
            vec!["应用层 TLS 可能仍提供端到端保护。"],
            "为该代理段选择经过验证的加密传输，并保持应用证书验证。",
        ),
        CertificateVerificationDisabled => (
            Confidence::High,
            Severity::Risk,
            "关闭证书验证",
            vec!["这是配置风险，不是监听已发生的证据。"],
            "恢复证书验证；需要自定义根时显式安装受信任证书。",
        ),
        DnsDifference => (
            Confidence::Medium,
            Severity::NeedsVerification,
            "DNS 解析差异",
            vec!["CDN、地理调度、分域 DNS、缓存和服务更新均可能产生差异。"],
            "结合域策略、查询时间、服务器和所选出口核对结果。",
        ),
        ResolutionPathMismatch => (
            Confidence::High,
            Severity::Risk,
            "解析路径不符",
            vec!["只有记录明确冲突时触发；不可见的系统解析内部路径不能推断为冲突。"],
            "检查指定网卡与解析器绑定，修复冲突后重测。",
        ),
        Ipv4Ipv6EgressDifference => (
            Confidence::Medium,
            Severity::Information,
            "IPv4/IPv6 出口差异",
            vec!["双栈分流或不同的地址族路由策略可产生此现象。"],
            "核对双栈策略及两地址族的实际固定路径。",
        ),
    };
    Finding {
        kind,
        confidence,
        severity,
        title: title.into(),
        explanation,
        alternatives: alternatives.into_iter().map(str::to_owned).collect(),
        recommendation: recommendation.into(),
        evidence,
    }
}
