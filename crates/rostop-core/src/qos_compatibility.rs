//! Concrete DDS requested/offered mismatches in a topic's endpoint snapshot.

use std::cmp::Reverse;
use std::fmt;
use std::time::Duration;

use crate::endpoint::{
    DurabilityKind, EndpointInfo, EndpointSets, LivelinessKind, QosSnapshot, ReliabilityKind,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum QosPolicy {
    Reliability,
    Durability,
    Liveliness,
    Deadline,
    LeaseDuration,
}

impl QosPolicy {
    pub fn name(self) -> &'static str {
        match self {
            Self::Reliability => "reliability",
            Self::Durability => "durability",
            Self::Liveliness => "liveliness",
            Self::Deadline => "deadline",
            Self::LeaseDuration => "lease duration",
        }
    }

    fn value(self, profile: &QosSnapshot) -> Option<PolicyValue> {
        match self {
            Self::Reliability => {
                let v = profile.reliability;
                (v != ReliabilityKind::Unknown).then_some(PolicyValue::Level {
                    strong: v == ReliabilityKind::Reliable,
                    label: v.as_str(),
                })
            }
            Self::Durability => {
                let v = profile.durability;
                (v != DurabilityKind::Unknown).then_some(PolicyValue::Level {
                    strong: v == DurabilityKind::TransientLocal,
                    label: v.as_str(),
                })
            }
            Self::Liveliness => {
                let v = profile.liveliness;
                (v != LivelinessKind::Unknown).then_some(PolicyValue::Level {
                    strong: v == LivelinessKind::ManualByTopic,
                    label: v.as_str(),
                })
            }
            Self::Deadline => profile.deadline.map(|d| PolicyValue::Interval(Reverse(d))),
            Self::LeaseDuration => profile
                .liveliness_lease
                .map(|d| PolicyValue::Interval(Reverse(d))),
        }
    }
}

// Values are compared only within one policy. Shorter intervals are stronger.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum PolicyValue {
    Level { strong: bool, label: &'static str },
    Interval(Reverse<Duration>),
}

impl fmt::Display for PolicyValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Level { label, .. } => f.write_str(label),
            Self::Interval(Reverse(duration)) => write!(f, "{duration:?}"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct QosMismatch {
    pub policy: QosPolicy,
    pub publisher: String,
    pub subscriber: String,
    pub offered: String,
    pub requested: String,
}

/// Select the weakest offer or strongest request, breaking ties by endpoint identity.
fn extreme<'a, K: Ord>(
    endpoints: &'a [EndpointInfo],
    topic_type: &str,
    policy: QosPolicy,
    order: impl Fn(PolicyValue) -> K,
) -> Option<(&'a EndpointInfo, PolicyValue)> {
    endpoints
        .iter()
        .filter(|ep| ep.topic_type == topic_type)
        .filter_map(|ep| Some((ep, policy.value(&ep.qos)?)))
        .min_by_key(|(ep, value)| {
            (
                order(*value),
                &ep.node_namespace,
                &ep.node_name,
                &ep.endpoint_gid,
            )
        })
}

/// Return one concrete pair per mismatched policy. At most five pairs are
/// produced, independent of how many endpoints are attached to the topic.
pub fn qos_mismatches(sets: &EndpointSets, topic_type: &str) -> Vec<QosMismatch> {
    let (Some(publishers), Some(subscribers)) = sets else {
        return Vec::new();
    };
    if topic_type.is_empty() || publishers.is_empty() || subscribers.is_empty() {
        return Vec::new();
    }
    use QosPolicy::*;
    [Reliability, Durability, Liveliness, Deadline, LeaseDuration]
        .into_iter()
        .filter_map(|policy| {
            let (publisher, offered) = extreme(publishers, topic_type, policy, |v| v)?;
            let (subscriber, requested) = extreme(subscribers, topic_type, policy, Reverse)?;
            (offered < requested).then(|| QosMismatch {
                policy,
                publisher: publisher.fully_qualified_node_name(),
                subscriber: subscriber.fully_qualified_node_name(),
                offered: offered.to_string(),
                requested: requested.to_string(),
            })
        })
        .collect()
}
