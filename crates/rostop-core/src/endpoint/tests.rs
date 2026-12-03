use super::*;
use std::time::Duration;

#[test]
fn duration_sentinels_normalise_to_none() {
    // DDS reports "infinite" / "default" as either Duration::MAX or
    // Duration::ZERO depending on the field. The normaliser collapses both
    // to None so the renderer doesn't have to know DDS magic numbers.
    assert_eq!(normalise_duration(Duration::MAX), None);
    assert_eq!(
        normalise_duration(Duration::from_nanos(i64::MAX as u64)),
        None
    );
    assert_eq!(normalise_duration(Duration::ZERO), None);
    assert_eq!(
        normalise_duration(Duration::from_millis(100)),
        Some(Duration::from_millis(100))
    );
}

#[test]
fn gid_hex_short_renders_first_eight_bytes() {
    let mut gid = vec![0u8; 24];
    gid[..8].copy_from_slice(&[0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef]);
    assert_eq!(gid_hex_short(&gid), "0123456789abcdef");
}

#[test]
fn gid_hex_short_handles_zero_filled_gid() {
    let gid = vec![0u8; 24];
    assert_eq!(gid_hex_short(&gid), "0000000000000000");
}

#[test]
fn gid_hex_short_truncates_to_available_bytes_when_short() {
    // RMW configs that emit fewer than 8 bytes still render — don't panic.
    let gid = vec![0xde, 0xad, 0xbe, 0xef];
    assert_eq!(gid_hex_short(&gid), "deadbeef");
}

#[test]
fn qos_history_keepall_ignores_depth_in_display() {
    let q = QosSnapshot {
        reliability: ReliabilityKind::Reliable,
        durability: DurabilityKind::Volatile,
        history: HistoryKind::KeepAll,
        depth: 0,
        deadline: None,
        lifespan: None,
        liveliness: LivelinessKind::Automatic,
        liveliness_lease: None,
    };
    assert_eq!(q.history_display(), "KeepAll");
}

#[test]
fn qos_history_keeplast_includes_depth() {
    let q = QosSnapshot {
        reliability: ReliabilityKind::Reliable,
        durability: DurabilityKind::Volatile,
        history: HistoryKind::KeepLast,
        depth: 10,
        deadline: None,
        lifespan: None,
        liveliness: LivelinessKind::Automatic,
        liveliness_lease: None,
    };
    assert_eq!(q.history_display(), "KeepLast(10)");
}

#[test]
fn endpoint_sort_key_is_namespace_then_node_name() {
    let a = sample_endpoint("/n2", "/");
    let b = sample_endpoint("/n1", "/");
    let c = sample_endpoint("/n0", "/ns");
    let mut v = vec![a.clone(), b.clone(), c.clone()];
    sort_endpoints(&mut v);
    // root namespace "/" sorts before "/ns"; within "/", n1 before n2.
    assert_eq!(v[0].node_name, "/n1");
    assert_eq!(v[1].node_name, "/n2");
    assert_eq!(v[2].node_name, "/n0");
}

#[test]
fn unknown_qos_renders_em_dash() {
    assert_eq!(ReliabilityKind::Unknown.as_str(), "—");
    assert_eq!(DurabilityKind::Unknown.as_str(), "—");
    assert_eq!(LivelinessKind::Unknown.as_str(), "—");
}

fn sample_endpoint(node: &str, ns: &str) -> EndpointInfo {
    EndpointInfo {
        node_name: node.into(),
        node_namespace: ns.into(),
        topic_type: "std_msgs/msg/String".into(),
        endpoint_gid: vec![0u8; 16],
        qos: QosSnapshot {
            reliability: ReliabilityKind::Reliable,
            durability: DurabilityKind::Volatile,
            history: HistoryKind::KeepLast,
            depth: 10,
            deadline: None,
            lifespan: None,
            liveliness: LivelinessKind::Automatic,
            liveliness_lease: None,
        },
    }
}

#[test]
fn qos_findings_report_only_the_incompatible_direction_for_each_policy() {
    use crate::qos_compatibility::{qos_mismatches, QosPolicy::*};
    let mut weak = sample_endpoint("source", "/sensors");
    weak.qos.reliability = ReliabilityKind::BestEffort;
    weak.qos.deadline = Some(Duration::from_secs(2));
    weak.qos.liveliness_lease = Some(Duration::from_secs(5));
    let mut strong = sample_endpoint("sink", "/nav");
    strong.qos.durability = DurabilityKind::TransientLocal;
    strong.qos.liveliness = LivelinessKind::ManualByTopic;
    strong.qos.deadline = Some(Duration::from_millis(100));
    strong.qos.liveliness_lease = Some(Duration::from_secs(1));
    let pairs = |a: &EndpointInfo, b: &EndpointInfo| {
        qos_mismatches(
            &(Some(vec![a.clone()]), Some(vec![b.clone()])),
            &a.topic_type,
        )
    };
    let found = pairs(&weak, &strong);
    let evidence: Vec<_> = found
        .iter()
        .map(|f| {
            assert_eq!(
                (&*f.publisher, &*f.subscriber),
                ("/sensors/source", "/nav/sink")
            );
            (f.policy, f.offered.as_str(), f.requested.as_str())
        })
        .collect();
    assert_eq!(
        evidence,
        [
            (Reliability, "BestEffort", "Reliable"),
            (Durability, "Volatile", "TransientLocal"),
            (Liveliness, "Automatic", "ManualByTopic"),
            (Deadline, "2s", "100ms"),
            (LeaseDuration, "5s", "1s"),
        ]
    );
    assert!(pairs(&strong, &weak).is_empty());
    assert!(pairs(&strong, &strong).is_empty());
    weak.qos.reliability = ReliabilityKind::Unknown;
    weak.qos.durability = DurabilityKind::Unknown;
    weak.qos.liveliness = LivelinessKind::Unknown;
    weak.qos.deadline = None;
    weak.qos.liveliness_lease = None;
    assert!(pairs(&weak, &strong).is_empty());
    assert!(pairs(&strong, &weak).is_empty());
}

#[test]
fn qos_findings_bound_witnesses_and_exclude_missing_or_unrelated_endpoints() {
    use crate::qos_compatibility::qos_mismatches;
    let reliable = sample_endpoint("map", "/");
    let ty = &reliable.topic_type;
    let mut weak = sample_endpoint("sensor", "/");
    weak.qos.reliability = ReliabilityKind::BestEffort;
    let mut wrong_type = weak.clone();
    wrong_type.topic_type = "std_msgs/msg/Bool".into();
    for pubs in [
        None,
        Some(vec![]),
        Some(vec![wrong_type.clone(), reliable.clone()]),
    ] {
        assert!(qos_mismatches(&(pubs, Some(vec![reliable.clone()])), ty).is_empty());
    }
    for subs in [None, Some(vec![]), Some(vec![wrong_type])] {
        assert!(qos_mismatches(&(Some(vec![weak.clone()]), subs), ty).is_empty());
    }
    let mut publishers = vec![weak.clone(); 1024];
    publishers.push(reliable.clone());
    publishers[993].node_name = "first_sensor".into();
    let mut subscribers = vec![reliable.clone(); 1024];
    subscribers[777].node_name = "first_map".into();
    for _ in 0..2 {
        let found = qos_mismatches(&(Some(publishers.clone()), Some(subscribers.clone())), ty);
        assert_eq!(found.len(), 1);
        assert_eq!(
            (&*found[0].publisher, &*found[0].subscriber),
            ("/first_sensor", "/first_map")
        );
        publishers.reverse();
        subscribers.reverse();
    }
}
