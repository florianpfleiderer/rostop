//! Demo backend — fabricates a plausible ROS 2 system for offline / talk-track
//! / portfolio use. Designed to look like a real mobile-robot stack so that
//! screenshots and recordings are persuasive.

use std::time::{Duration, Instant};

use rostop_core::endpoint::{
    DurabilityKind, EndpointInfo, HistoryKind, LivelinessKind, QosSnapshot, ReliabilityKind,
};
use rostop_core::message::DynamicValue;

use super::{BackendEvent, Observation, RosBackend};

struct DemoTopic {
    name: &'static str,
    type_name: &'static str,
    publishers: u32,
    subscribers: u32,
    rate_hz: f64,
    bytes_per_msg: u32,
    next_emit: Duration, // time relative to backend start
    seq: u64,
    /// Optional jitter as a fraction of the period. 0.0 = perfectly regular.
    jitter: f64,
}

pub struct DemoBackend {
    start: Instant,
    topics: Vec<DemoTopic>,
    announced: bool,
    paused: bool,
}

impl DemoBackend {
    pub fn new() -> Self {
        Self {
            start: Instant::now(),
            topics: default_topics(),
            announced: false,
            paused: false,
        }
    }

    fn emit_due(&mut self, now: Duration, out: &mut Vec<BackendEvent>) -> bool {
        let mut emitted_any = false;
        for t in self.topics.iter_mut() {
            if now.saturating_sub(t.next_emit) > Duration::from_secs(1) {
                t.next_emit = now;
            }
            while t.next_emit <= now {
                // The demo heartbeat runs for two seconds in each 12-second cycle.
                if t.name == "/demo/heartbeat" {
                    let phase =
                        Duration::new(t.next_emit.as_secs() % 12, t.next_emit.subsec_nanos());
                    if phase >= Duration::from_secs(2) {
                        t.next_emit += Duration::from_secs(12) - phase;
                        continue;
                    }
                }
                let value = build_value(t);
                out.push(BackendEvent::Sample {
                    name: t.name.into(),
                    bytes: t.bytes_per_msg,
                    value,
                    at: self.start + t.next_emit,
                });
                t.seq = t.seq.wrapping_add(1);
                let period_s = 1.0 / t.rate_hz;
                let jitter_s = if t.jitter > 0.0 {
                    let phase = (t.seq as f64 * 1.6180339887) % 1.0;
                    (phase - 0.5) * 2.0 * period_s * t.jitter
                } else {
                    0.0
                };
                t.next_emit += Duration::from_secs_f64((period_s + jitter_s).max(1e-4));
                emitted_any = true;
            }
        }
        emitted_any
    }
}

impl Default for DemoBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl RosBackend for DemoBackend {
    fn epoch(&self) -> Option<Instant> {
        Some(self.start)
    }

    fn observe(&mut self, _: Option<&str>, _: bool, paused: bool) {
        if self.paused && !paused {
            let now = self.start.elapsed();
            for topic in &mut self.topics {
                topic.next_emit = now;
            }
        }
        self.paused = paused;
    }

    fn label(&self) -> &'static str {
        "demo"
    }

    fn poll(&mut self, budget: Duration) -> Vec<BackendEvent> {
        let mut out = Vec::new();
        if !self.announced {
            for t in &self.topics {
                out.push(BackendEvent::Topic {
                    name: t.name.into(),
                    type_name: t.type_name.into(),
                    publishers: t.publishers,
                    subscribers: t.subscribers,
                });
                out.push(BackendEvent::Observation {
                    name: t.name.into(),
                    state: Observation::Measured,
                    renewed: false,
                });
                let mut publishers =
                    fake_endpoints("/demo_pub", t.type_name, t.publishers as usize);
                let mut subscribers =
                    fake_endpoints("/demo_sub", t.type_name, t.subscribers as usize);
                if t.name == "/scan" {
                    publishers[0].node_name = "lidar".into();
                    publishers[0].qos.reliability = ReliabilityKind::BestEffort;
                    subscribers[0].node_name = "localization".into();
                    subscribers[0].qos.reliability = ReliabilityKind::BestEffort;
                    subscribers[1].node_name = "mapping".into();
                }
                out.push(BackendEvent::Endpoints {
                    topic: t.name.into(),
                    publishers: Some(publishers),
                    subscribers: Some(subscribers),
                });
            }
            for (name, type_name, state) in [
                (
                    "/demo/unmeasured",
                    "std_msgs/msg/Bool",
                    Observation::Unavailable("not measured".into()),
                ),
                (
                    "/demo/type_conflict",
                    "std_msgs/msg/Bool | std_msgs/msg/String",
                    Observation::TypeConflict(
                        "ambiguous types: std_msgs/msg/Bool, std_msgs/msg/String".into(),
                    ),
                ),
            ] {
                out.push(BackendEvent::Topic {
                    name: name.into(),
                    type_name: type_name.into(),
                    publishers: 1,
                    subscribers: 1,
                });
                out.push(BackendEvent::Observation {
                    name: name.into(),
                    state,
                    renewed: false,
                });
            }
            self.announced = true;
        }
        if self.paused {
            return out;
        }
        let deadline = Instant::now() + budget;
        loop {
            let emitted_any = self.emit_due(self.start.elapsed(), &mut out);
            // If we've passed the budget, exit. Otherwise sleep until next event.
            let now2 = Instant::now();
            if now2 >= deadline {
                break;
            }
            if !emitted_any {
                // Sleep until next emit or deadline, whichever is sooner.
                let next = self
                    .topics
                    .iter()
                    .map(|t| t.next_emit)
                    .min()
                    .unwrap_or(Duration::from_millis(50));
                let until_next = next.saturating_sub(self.start.elapsed());
                let sleep_for = until_next.min(deadline - now2);
                if !sleep_for.is_zero() {
                    std::thread::sleep(sleep_for);
                }
            }
        }
        out
    }
}

fn build_value(t: &DemoTopic) -> DynamicValue {
    let phase = (t.seq as f64 * 0.1).sin();
    let now_s = t.next_emit.as_secs_f64();
    match t.type_name {
        "sensor_msgs/msg/LaserScan" => DynamicValue::Struct(vec![
            (
                "header".into(),
                DynamicValue::Struct(vec![
                    ("frame_id".into(), DynamicValue::Str("laser".into())),
                    ("stamp_sec".into(), DynamicValue::F64(now_s)),
                ]),
            ),
            ("angle_min".into(), DynamicValue::F64(-std::f64::consts::PI)),
            ("angle_max".into(), DynamicValue::F64(std::f64::consts::PI)),
            ("ranges".into(), DynamicValue::Bytes(720 * 4)),
        ]),
        "sensor_msgs/msg/Image" => DynamicValue::Struct(vec![
            (
                "header".into(),
                DynamicValue::Struct(vec![
                    ("frame_id".into(), DynamicValue::Str("camera".into())),
                    ("stamp_sec".into(), DynamicValue::F64(now_s)),
                ]),
            ),
            ("height".into(), DynamicValue::U64(720)),
            ("width".into(), DynamicValue::U64(1280)),
            ("encoding".into(), DynamicValue::Str("rgb8".into())),
            ("data".into(), DynamicValue::Bytes(720 * 1280 * 3)),
        ]),
        "geometry_msgs/msg/Twist" => {
            // A low-frequency command with a small high-frequency ripple makes
            // the demo waveform immediately useful: the overall motion and
            // controller noise are both visible at different time windows.
            let linear_x = 0.45
                + 0.08 * (std::f64::consts::TAU * 0.7 * now_s).sin()
                + 0.018 * (std::f64::consts::TAU * 6.0 * now_s).sin();
            let angular_z = 0.32 * (std::f64::consts::TAU * 0.35 * now_s).sin();
            DynamicValue::Struct(vec![
                (
                    "linear".into(),
                    DynamicValue::Struct(vec![
                        ("x".into(), DynamicValue::F64(linear_x)),
                        ("y".into(), DynamicValue::F64(0.0)),
                        ("z".into(), DynamicValue::F64(0.0)),
                    ]),
                ),
                (
                    "angular".into(),
                    DynamicValue::Struct(vec![
                        ("x".into(), DynamicValue::F64(0.0)),
                        ("y".into(), DynamicValue::F64(0.0)),
                        ("z".into(), DynamicValue::F64(angular_z)),
                    ]),
                ),
            ])
        }
        "tf2_msgs/msg/TFMessage" => DynamicValue::Struct(vec![(
            "transforms".into(),
            DynamicValue::Array(vec![DynamicValue::Struct(vec![
                (
                    "child_frame_id".into(),
                    DynamicValue::Str("base_link".into()),
                ),
                ("parent_frame_id".into(), DynamicValue::Str("odom".into())),
                ("translation_x".into(), DynamicValue::F64(2.5 + phase)),
            ])]),
        )]),
        "nav_msgs/msg/Odometry" => DynamicValue::Struct(vec![
            (
                "header".into(),
                DynamicValue::Struct(vec![
                    ("frame_id".into(), DynamicValue::Str("odom".into())),
                    ("stamp_sec".into(), DynamicValue::F64(now_s)),
                ]),
            ),
            (
                "child_frame_id".into(),
                DynamicValue::Str("base_link".into()),
            ),
            (
                "pose_position".into(),
                DynamicValue::Struct(vec![
                    ("x".into(), DynamicValue::F64(2.5 + phase)),
                    ("y".into(), DynamicValue::F64(1.0 + 0.2 * phase)),
                    ("z".into(), DynamicValue::F64(0.0)),
                ]),
            ),
            (
                "twist_linear".into(),
                DynamicValue::Struct(vec![
                    ("x".into(), DynamicValue::F64(0.45)),
                    ("y".into(), DynamicValue::F64(0.0)),
                    ("z".into(), DynamicValue::F64(0.0)),
                ]),
            ),
        ]),
        "diagnostic_msgs/msg/DiagnosticArray" => DynamicValue::Struct(vec![
            (
                "header".into(),
                DynamicValue::Struct(vec![("stamp_sec".into(), DynamicValue::F64(now_s))]),
            ),
            (
                "status".into(),
                DynamicValue::Array(vec![
                    DynamicValue::Struct(vec![
                        ("name".into(), DynamicValue::Str("battery".into())),
                        ("level".into(), DynamicValue::U64(0)),
                        ("message".into(), DynamicValue::Str("OK 78%".into())),
                    ]),
                    DynamicValue::Struct(vec![
                        ("name".into(), DynamicValue::Str("motors".into())),
                        ("level".into(), DynamicValue::U64(0)),
                        ("message".into(), DynamicValue::Str("OK".into())),
                    ]),
                ]),
            ),
        ]),
        "std_msgs/msg/UInt64" => {
            DynamicValue::Struct(vec![("data".into(), DynamicValue::U64(t.seq))])
        }
        _ => DynamicValue::Struct(vec![("seq".into(), DynamicValue::U64(t.seq))]),
    }
}

fn fake_endpoints(node_prefix: &str, topic_type: &str, count: usize) -> Vec<EndpointInfo> {
    (0..count)
        .map(|i| EndpointInfo {
            node_name: if count > 1 {
                format!("{node_prefix}_{i}")
            } else {
                node_prefix.into()
            },
            node_namespace: "/".into(),
            topic_type: topic_type.into(),
            endpoint_gid: {
                let mut g = vec![0u8; 16];
                g[0] = i as u8;
                g
            },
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
        })
        .collect()
}

fn default_topics() -> Vec<DemoTopic> {
    let zero = Duration::from_secs(0);
    vec![
        DemoTopic {
            name: "/demo/heartbeat",
            type_name: "std_msgs/msg/UInt64",
            publishers: 1,
            subscribers: 1,
            rate_hz: 5.0,
            bytes_per_msg: 12,
            next_emit: zero,
            seq: 0,
            jitter: 0.0,
        },
        DemoTopic {
            name: "/scan",
            type_name: "sensor_msgs/msg/LaserScan",
            publishers: 1,
            subscribers: 2,
            rate_hz: 40.0,
            bytes_per_msg: 2_900,
            next_emit: zero,
            seq: 0,
            jitter: 0.02,
        },
        DemoTopic {
            name: "/camera/image_raw",
            type_name: "sensor_msgs/msg/Image",
            publishers: 1,
            subscribers: 1,
            rate_hz: 30.0,
            bytes_per_msg: 720 * 1280 * 3 + 60,
            next_emit: zero,
            seq: 0,
            jitter: 0.05,
        },
        DemoTopic {
            name: "/cmd_vel",
            type_name: "geometry_msgs/msg/Twist",
            publishers: 1,
            subscribers: 1,
            rate_hz: 100.0,
            bytes_per_msg: 48,
            next_emit: zero,
            seq: 0,
            jitter: 0.01,
        },
        DemoTopic {
            name: "/tf",
            type_name: "tf2_msgs/msg/TFMessage",
            publishers: 3,
            subscribers: 4,
            rate_hz: 50.0,
            bytes_per_msg: 220,
            next_emit: zero,
            seq: 0,
            jitter: 0.03,
        },
        DemoTopic {
            name: "/odom",
            type_name: "nav_msgs/msg/Odometry",
            publishers: 1,
            subscribers: 2,
            rate_hz: 50.0,
            bytes_per_msg: 720,
            next_emit: zero,
            seq: 0,
            jitter: 0.01,
        },
        DemoTopic {
            name: "/diagnostics",
            type_name: "diagnostic_msgs/msg/DiagnosticArray",
            publishers: 5,
            subscribers: 1,
            rate_hz: 1.0,
            bytes_per_msg: 1_400,
            next_emit: zero,
            seq: 0,
            jitter: 0.10,
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paused_demo_discovers_topics_and_skips_missed_emissions() {
        let mut backend = DemoBackend::new();
        backend.observe(None, false, true);
        let events = backend.poll(Duration::ZERO);
        assert!(events
            .iter()
            .any(|e| matches!(e, BackendEvent::Topic { .. })));
        assert!(!events
            .iter()
            .any(|e| matches!(e, BackendEvent::Sample { .. })));
        backend.start -= Duration::from_secs(3600);
        let resume = backend.start.elapsed();
        backend.observe(None, false, false);
        assert!(backend.topics.iter().all(|topic| topic.next_emit >= resume));
    }

    #[test]
    fn demo_radar_ranks_conflict_then_silence_and_recovers_on_schedule() {
        use crate::app::App;
        let mut demo = DemoBackend::new();
        let mut app = App::new(Box::new(DemoBackend::new()));
        app.start = demo.start;
        app.radar = Some(Default::default());
        app.ingest_for_tests(demo.poll(Duration::ZERO));
        for second in 1..=12 {
            let at = Duration::from_secs(second);
            let mut events = Vec::new();
            demo.emit_due(at, &mut events);
            app.ingest_for_tests(events);
            app.refresh_radar(at.as_nanos() as u64);
            let topics: Vec<_> = app
                .radar
                .as_ref()
                .unwrap()
                .findings
                .iter()
                .map(|f| f.topic.as_str())
                .collect();
            if (7..12).contains(&second) {
                assert_eq!(topics, ["/demo/type_conflict", "/scan", "/demo/heartbeat"]);
            } else {
                assert_eq!(topics, ["/demo/type_conflict", "/scan"]);
            }
        }
    }

    #[test]
    fn announces_topics_on_first_poll() {
        let mut b = DemoBackend::new();
        let events = b.poll(Duration::from_millis(0));
        let topic_events: Vec<&BackendEvent> = events
            .iter()
            .filter(|e| matches!(e, BackendEvent::Topic { .. }))
            .collect();
        assert!(
            topic_events.len() >= 5,
            "expected several topics, got {topic_events:?}"
        );
        let mut b2 = b;
        let events2 = b2.poll(Duration::from_millis(0));
        assert!(
            events2
                .iter()
                .all(|e| !matches!(e, BackendEvent::Topic { .. })),
            "topics should not be re-announced on subsequent polls"
        );
    }

    #[test]
    fn emits_samples_over_time() {
        let mut b = DemoBackend::new();
        let _ = b.poll(Duration::from_millis(0));
        let events = b.poll(Duration::from_millis(200));
        let samples: Vec<&BackendEvent> = events
            .iter()
            .filter(|e| matches!(e, BackendEvent::Sample { .. }))
            .collect();
        assert!(!samples.is_empty(), "expected samples in 200 ms, got none");
    }

    #[test]
    fn cmd_vel_emits_about_100_hz() {
        let mut b = DemoBackend::new();
        let _ = b.poll(Duration::from_millis(0));
        let events = b.poll(Duration::from_millis(500));
        let cmd_vel_samples = events
            .iter()
            .filter(|e| matches!(e, BackendEvent::Sample { name, .. } if name == "/cmd_vel"))
            .count();
        // 100 Hz × 0.5 s = ~50 ± slop
        assert!(
            (30..=70).contains(&cmd_vel_samples),
            "expected ~50 cmd_vel samples in 500 ms, got {cmd_vel_samples}"
        );
    }
}
