//! Ranked findings for the current graph. The view owns only its current snapshot.

use std::collections::HashMap;

use rostop_core::registry::TopicRegistry;

use crate::backend::Observation;

#[derive(Debug)]
pub(crate) enum Evidence {
    TypeConflict(String),
    Silence { quiet_ns: u64 },
}

impl Evidence {
    pub fn label(&self) -> &'static str {
        match self {
            Self::TypeConflict(_) => "ERROR  Type conflict",
            Self::Silence { .. } => "WARN   Silent stream",
        }
    }

    pub fn hint(&self) -> &'static str {
        match self {
            Self::TypeConflict(_) => {
                "Check that endpoints agree on the message type or remap the topic."
            }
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
        now_ns: u64,
        since_ns: u64,
        traffic_available: bool,
    ) {
        let previous = self
            .findings
            .get(self.selected)
            .map(|finding| finding.topic.clone());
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
        self.findings.sort_unstable_by(|a, b| {
            let is_warning = |f: &Finding| matches!(f.evidence, Evidence::Silence { .. });
            is_warning(a)
                .cmp(&is_warning(b))
                .then_with(|| a.topic.cmp(&b.topic))
        });
        self.selected = self
            .findings
            .iter()
            .position(|f| Some(&f.topic) == previous.as_ref())
            .unwrap_or(self.selected.min(self.findings.len().saturating_sub(1)));
    }

    pub(crate) fn move_by(&mut self, delta: isize) {
        self.selected = self
            .selected
            .saturating_add_signed(delta)
            .min(self.findings.len().saturating_sub(1));
    }
}
