//! Ranked findings for the current graph. The view owns only its current snapshot.

use std::collections::HashMap;

use rostop_core::qos_compatibility::{QosMismatch, QosPolicy};
use rostop_core::registry::TopicRegistry;

use crate::backend::Observation;

#[derive(Debug)]
pub(crate) enum Evidence {
    TypeConflict(String),
    Qos(QosMismatch),
    Silence { quiet_ns: u64 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum FindingKind {
    TypeConflict,
    Qos(QosPolicy),
    Silence,
}

impl Evidence {
    fn kind(&self) -> FindingKind {
        match self {
            Self::TypeConflict(_) => FindingKind::TypeConflict,
            Self::Qos(mismatch) => FindingKind::Qos(mismatch.policy),
            Self::Silence { .. } => FindingKind::Silence,
        }
    }

    pub fn label(&self) -> String {
        match self {
            Self::TypeConflict(_) => "ERROR  Type conflict".into(),
            Self::Qos(mismatch) => format!("ERROR  DDS QoS {}", mismatch.policy.name()),
            Self::Silence { .. } => "WARN   Silent stream".into(),
        }
    }

    pub fn hint(&self) -> &'static str {
        match self {
            Self::TypeConflict(_) => {
                "Check that endpoints agree on the message type or remap the topic."
            }
            Self::Qos(mismatch) => match mismatch.policy {
                QosPolicy::Reliability => {
                    "Offer reliable delivery or configure the subscriber to accept best effort."
                }
                QosPolicy::Durability => {
                    "Offer transient local durability or request volatile durability."
                }
                QosPolicy::Liveliness => {
                    "Offer manual-by-topic liveliness or request automatic liveliness."
                }
                QosPolicy::Deadline => {
                    "Shorten the offered deadline or increase the subscriber's requested deadline."
                }
                QosPolicy::LeaseDuration => {
                    "Shorten the offered lease or increase the subscriber's requested lease."
                }
            },
            Self::Silence { .. } => {
                "Check whether the publisher is running and expected to send periodically."
            }
        }
    }
}

#[derive(Debug)]
pub(crate) struct Finding {
    pub topic: String,
    pub evidence: Evidence,
}

#[derive(Default)]
pub struct Radar {
    pub(crate) findings: Vec<Finding>,
    pub(crate) selected: usize,
    pub(crate) measured: usize,
}

impl Radar {
    pub(crate) fn refresh(
        &mut self,
        registry: &TopicRegistry,
        observations: &HashMap<String, Observation>,
        qos_findings: &HashMap<String, Vec<QosMismatch>>,
        now_ns: u64,
        since_ns: u64,
        traffic_available: bool,
    ) {
        let previous = self
            .findings
            .get(self.selected)
            .map(|finding| (finding.topic.clone(), finding.evidence.kind()));
        self.findings.clear();
        self.measured = 0;
        for (topic, state) in observations {
            let Some(entry) = registry.get(topic) else {
                continue;
            };
            let evidence = match state {
                Observation::TypeConflict(reason) => Evidence::TypeConflict(reason.clone()),
                Observation::Measured if traffic_available => {
                    self.measured += 1;
                    let Some(quiet_ns) = entry.stats.silence_ns(now_ns, since_ns) else {
                        continue;
                    };
                    Evidence::Silence { quiet_ns }
                }
                _ => continue,
            };
            self.findings.push(Finding {
                topic: topic.clone(),
                evidence,
            });
        }
        for (topic, mismatches) in qos_findings {
            self.findings
                .extend(mismatches.iter().map(|mismatch| Finding {
                    topic: topic.clone(),
                    evidence: Evidence::Qos(mismatch.clone()),
                }));
        }
        self.findings.sort_unstable_by(|a, b| {
            let is_warning = |f: &Finding| matches!(f.evidence, Evidence::Silence { .. });
            is_warning(a)
                .cmp(&is_warning(b))
                .then_with(|| a.topic.cmp(&b.topic))
                .then_with(|| a.evidence.kind().cmp(&b.evidence.kind()))
        });
        self.selected = self
            .findings
            .iter()
            .position(|f| {
                previous
                    .as_ref()
                    .is_some_and(|(topic, kind)| f.topic == *topic && f.evidence.kind() == *kind)
            })
            .unwrap_or(self.selected.min(self.findings.len().saturating_sub(1)));
    }

    pub(crate) fn move_by(&mut self, delta: isize) {
        self.selected = self
            .selected
            .saturating_add_signed(delta)
            .min(self.findings.len().saturating_sub(1));
    }
}
