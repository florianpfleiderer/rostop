//! Live backend backed by [`r2r`] — the real ROS 2 implementation.
//!
//! Gated behind the `live` cargo feature so hosts without a ROS 2 install can
//! still build and run `cargo test --workspace` against `rostop-core` and the
//! demo backend.
//!
//! The worker replaces pending graph snapshots and records every raw delivery in
//! the rolling measurement window. The UI drains timestamped measurement batches
//! and one optional decoded preview per observed topic.

use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::Context as _;
use futures::executor::LocalPool;
use futures::task::LocalSpawnExt;
use futures::{FutureExt, StreamExt};

use rostop_core::endpoint::{
    normalise_duration, DurabilityKind, EndpointInfo, HistoryKind, LivelinessKind, QosSnapshot,
    ReliabilityKind,
};
use rostop_core::message::DynamicValue;
use rostop_core::stats::TopicStats;

use crate::backend::{BackendEvent, Observation, RosBackend};
use crate::domain::{resolve_domain, DomainId, DomainProbeResult, ProbeConfig};

const GRAPH_POLL_INTERVAL: Duration = Duration::from_millis(500);
const SPIN_TICK: Duration = Duration::from_millis(50);
const PREVIEW_INTERVAL: Duration = Duration::from_millis(100);

#[derive(Default, Clone)]
struct Interest {
    selected: Option<String>,
    all: bool,
    paused: bool,
}

struct Ingress {
    stats: TopicStats,
    sequence: u64,
    drops: u64,
    preview: Option<(Instant, DynamicValue)>,
    dirty: bool,
    decode_failed: bool,
}

impl Default for Ingress {
    fn default() -> Self {
        Self {
            stats: TopicStats::new(1_000_000_000),
            sequence: 0,
            drops: 0,
            preview: None,
            dirty: true,
            decode_failed: false,
        }
    }
}

impl Ingress {
    fn record(&mut self, ns: u64, bytes: usize) {
        self.stats.record(ns, bytes as u32);
        self.sequence += 1;
        self.dirty = true;
    }

    fn preview(&mut self, at: Instant, value: DynamicValue, failed: bool) {
        if self.preview.replace((at, value)).is_some() {
            self.drops += 1;
        }
        self.decode_failed = failed;
        self.dirty = true;
    }

    fn drain(&mut self, name: &str) -> Option<BackendEvent> {
        if !std::mem::take(&mut self.dirty) {
            return None;
        }
        Some(BackendEvent::Measurement {
            name: name.into(),
            stats: std::mem::replace(&mut self.stats, TopicStats::new(1_000_000_000)),
            sequence: self.sequence,
            drops: self.drops,
            preview: self.preview.take(),
            decode_failed: self.decode_failed,
        })
    }
}

type Meter = Arc<Mutex<Ingress>>;

struct GraphTopic {
    type_name: String,
    endpoints: rostop_core::endpoint::EndpointSets,
    status: Observation,
    meter: Option<Meter>,
}

#[derive(Default)]
struct Exchange {
    interest: Interest,
    graph: Option<HashMap<String, GraphTopic>>,
    error: Option<String>,
}

pub struct LiveBackend {
    domain_id: DomainId,
    start: Instant,
    exchange: Arc<Mutex<Exchange>>,
    topics: HashMap<String, GraphTopic>,
    shutdown_tx: Sender<()>,
    spin_thread: Option<thread::JoinHandle<()>>,
}

impl LiveBackend {
    pub fn new() -> anyhow::Result<Self> {
        let domain = resolve_domain(None, std::env::var("ROS_DOMAIN_ID").ok().as_deref())?;
        Self::new_for_domain(domain)
    }

    pub fn new_for_domain(domain_id: DomainId) -> anyhow::Result<Self> {
        std::env::set_var("ROS_DOMAIN_ID", domain_id.to_string());
        let start = Instant::now();
        let exchange = Arc::new(Mutex::new(Exchange::default()));
        let worker_exchange = exchange.clone();
        let (shutdown_tx, shutdown_rx) = mpsc::channel();
        let (init_tx, init_rx) = mpsc::sync_channel(1);
        let spin_thread = thread::Builder::new()
            .name("rostop-live-spin".into())
            .spawn(move || {
                // r2r exposes subscription GIDs through graph queries. A unique node
                // identity lets us resolve this observer's endpoints on shared hosts.
                use std::hash::BuildHasher;
                let name = format!(
                    "rostop_{:x}",
                    std::collections::hash_map::RandomState::new().hash_one(start)
                );
                let node = r2r::Context::create().and_then(|ctx| r2r::Node::create(ctx, &name, ""));
                match node {
                    Ok(node) => {
                        let _ = init_tx.send(Ok(()));
                        spin_loop(node, &name, start, worker_exchange, shutdown_rx);
                    }
                    Err(error) => {
                        let _ = init_tx.send(Err(error));
                    }
                }
            })?;
        init_rx.recv()?.context("initializing ROS observer")?;
        Ok(Self {
            domain_id,
            start,
            exchange,
            topics: HashMap::new(),
            shutdown_tx,
            spin_thread: Some(spin_thread),
        })
    }
}

impl Drop for LiveBackend {
    fn drop(&mut self) {
        let _ = self.shutdown_tx.send(());
        if let Some(worker) = self.spin_thread.take() {
            let _ = worker.join();
        }
    }
}

impl RosBackend for LiveBackend {
    fn observe(&mut self, selected: Option<&str>, all: bool, paused: bool) {
        self.exchange.lock().unwrap().interest = Interest {
            selected: selected.map(String::from),
            all,
            paused,
        };
    }
    fn epoch(&self) -> Option<Instant> {
        Some(self.start)
    }
    fn label(&self) -> &'static str {
        "live"
    }
    fn domain_id(&self) -> Option<DomainId> {
        Some(self.domain_id)
    }

    fn poll(&mut self, budget: Duration) -> Vec<BackendEvent> {
        let mut events = Vec::new();
        let (graph, error) = {
            let mut shared = self.exchange.lock().unwrap();
            (shared.graph.take(), shared.error.take())
        };
        if graph.is_some() && error.is_none() {
            events.push(BackendEvent::Health(None));
        }
        if let Some(graph) = graph {
            for (name, old) in &self.topics {
                if graph
                    .get(name)
                    .is_none_or(|new| new.type_name != old.type_name)
                {
                    events.push(BackendEvent::TopicRemoved(name.clone()));
                }
            }
            for (name, topic) in &graph {
                if self
                    .topics
                    .get(name)
                    .is_none_or(|old| old.type_name != topic.type_name)
                {
                    events.push(BackendEvent::Topic {
                        name: name.clone(),
                        type_name: topic.type_name.clone(),
                        publishers: 0,
                        subscribers: 0,
                    });
                }
                let (publishers, subscribers) = &topic.endpoints;
                events.push(BackendEvent::Endpoints {
                    topic: name.clone(),
                    publishers: publishers.clone(),
                    subscribers: subscribers.clone(),
                });
                // A new subscription has its own arrival history, including when both
                // graph snapshots report the topic as measured.
                let renewed = self
                    .topics
                    .get(name)
                    .and_then(|old| old.meter.as_ref())
                    .zip(topic.meter.as_ref())
                    .is_some_and(|(old, new)| !Arc::ptr_eq(old, new));
                events.push(BackendEvent::Observation {
                    name: name.clone(),
                    renewed,
                    state: topic.status.clone(),
                });
            }
            self.topics = graph;
        }
        for (name, topic) in &self.topics {
            if let Some(meter) = &topic.meter {
                events.extend(meter.lock().unwrap().drain(name));
            }
        }
        if let Some(error) = error {
            events.push(BackendEvent::Health(Some(error)));
        }
        if self.spin_thread.as_ref().is_some_and(|t| t.is_finished()) {
            events.push(BackendEvent::Health(Some("ROS worker stopped".into())));
        }
        if events.is_empty() && !budget.is_zero() {
            thread::sleep(budget.min(SPIN_TICK));
        }
        events
    }
}

struct Subscription {
    type_name: String,
    qos: QosSnapshot,
    meter: Option<Meter>,
    cancel: Option<futures::channel::oneshot::Sender<()>>,
    retry_at: Instant,
    retry_delay: Duration,
    error: String,
}

fn endpoint(info: r2r::TopicEndpointInfo) -> EndpointInfo {
    EndpointInfo {
        node_name: info.node_name,
        node_namespace: info.node_namespace,
        topic_type: info.topic_type,
        endpoint_gid: info.endpoint_gid.to_vec(),
        qos: qos_from_r2r(info.qos_profile),
    }
}

fn spin_loop(
    mut node: r2r::Node,
    own_name: &str,
    start: Instant,
    shared: Arc<Mutex<Exchange>>,
    shutdown: Receiver<()>,
) {
    let mut pool = LocalPool::new();
    let spawner = pool.spawner();
    let mut subscriptions: HashMap<String, Subscription> = HashMap::new();
    let mut next_poll = start;
    while shutdown.try_recv().is_err() {
        if Instant::now() >= next_poll {
            next_poll = Instant::now() + GRAPH_POLL_INTERVAL;
            match node.get_topic_names_and_types() {
                Err(e) => shared.lock().unwrap().error = Some(format!("Graph unavailable: {e}")),
                Ok(names) => {
                    let interest = shared.lock().unwrap().interest.clone();
                    let mut graph = HashMap::new();
                    for (name, mut types) in names {
                        types.sort();
                        types.dedup();
                        let pubs = node.get_publishers_info_by_topic(&name, false).ok();
                        let subs =
                            node.get_subscriptions_info_by_topic(&name, false)
                                .ok()
                                .map(|list| {
                                    let own: HashSet<_> = list
                                        .iter()
                                        .filter(|s| {
                                            s.node_name == own_name && s.node_namespace == "/"
                                        })
                                        .map(|s| s.endpoint_gid)
                                        .collect();
                                    list.into_iter()
                                        .filter(|s| !own.contains(&s.endpoint_gid))
                                        .map(endpoint)
                                        .collect()
                                });
                        let wanted = interest.all || interest.selected.as_ref() == Some(&name);
                        let mut status = Observation::Unavailable("not measured".into());
                        if types.len() != 1 {
                            status = if types.is_empty() {
                                Observation::Unavailable("no advertised type".into())
                            } else {
                                Observation::TypeConflict(format!(
                                    "ambiguous types: {}",
                                    types.join(", ")
                                ))
                            };
                            subscriptions.remove(&name);
                        } else if wanted {
                            let profiles: Vec<_> = pubs
                                .iter()
                                .flatten()
                                .map(|p| p.qos_profile.clone())
                                .collect();
                            let qos = if profiles.is_empty() {
                                r2r::QosProfile::default()
                            } else {
                                derive_compatible_qos(&profiles)
                            };
                            let fingerprint = qos_from_r2r(qos.clone());
                            let replace = subscriptions.get(&name).is_none_or(|s| {
                                s.type_name != types[0]
                                    || (pubs.is_some() && s.qos != fingerprint)
                                    || (s.meter.is_none() && Instant::now() >= s.retry_at)
                                    || s.cancel.as_ref().is_some_and(|c| c.is_canceled())
                            });
                            if replace {
                                let retry_delay = subscriptions
                                    .remove(&name)
                                    .filter(|s| {
                                        s.meter.is_none()
                                            && s.type_name == types[0]
                                            && s.qos == fingerprint
                                    })
                                    .map_or(GRAPH_POLL_INTERVAL, |s| {
                                        (s.retry_delay * 2).min(Duration::from_secs(8))
                                    });
                                let mut sub = Subscription {
                                    type_name: types[0].clone(),
                                    qos: fingerprint,
                                    meter: None,
                                    cancel: None,
                                    retry_at: Instant::now() + retry_delay,
                                    retry_delay,
                                    error: String::new(),
                                };
                                match node.subscribe_raw(&name, &types[0], qos) {
                                    Ok(stream) => {
                                        let (cancel, stopped) =
                                            futures::channel::oneshot::channel();
                                        let meter = Meter::default();
                                        let task = collect(
                                            stream,
                                            stopped,
                                            meter.clone(),
                                            shared.clone(),
                                            name.clone(),
                                            types[0].clone(),
                                            start,
                                        );
                                        spawner.spawn_local(task).expect("live executor is active");
                                        sub.meter = Some(meter);
                                        sub.cancel = Some(cancel);
                                    }
                                    Err(e) => sub.error = format!("subscription error: {e}"),
                                }
                                subscriptions.insert(name.clone(), sub);
                            }
                            let sub = &subscriptions[&name];
                            status = if sub.meter.is_some() {
                                Observation::Measured
                            } else {
                                Observation::Unavailable(sub.error.clone())
                            };
                        } else {
                            subscriptions.remove(&name);
                        }
                        let meter = subscriptions.get(&name).and_then(|s| s.meter.clone());
                        graph.insert(
                            name,
                            GraphTopic {
                                type_name: types.join(" | "),
                                meter,
                                status,
                                endpoints: (
                                    pubs.map(|v| v.into_iter().map(endpoint).collect()),
                                    subs,
                                ),
                            },
                        );
                    }
                    subscriptions.retain(|name, _| graph.contains_key(name));
                    let mut exchange = shared.lock().unwrap();
                    exchange.graph = Some(graph);
                    exchange.error = None;
                }
            }
        }
        node.spin_once(SPIN_TICK);
        pool.run_until_stalled();
    }
}

async fn collect(
    stream: impl futures::Stream<Item = Vec<u8>> + Unpin,
    stopped: futures::channel::oneshot::Receiver<()>,
    meter: Meter,
    shared: Arc<Mutex<Exchange>>,
    name: String,
    ty: String,
    start: Instant,
) {
    let mut stream = stream.fuse();
    let mut stopped = stopped.fuse();
    let mut decoder = None;
    let mut next_preview = start;
    loop {
        let bytes = futures::select_biased! {
            _ = stopped => break,
            bytes = stream.next() => match bytes { Some(bytes) => bytes, None => break },
        };
        let at = Instant::now();
        let inspect = {
            let guard = shared.lock().unwrap();
            if guard.interest.paused {
                continue;
            }
            guard.interest.selected.as_ref() == Some(&name)
        };
        meter
            .lock()
            .unwrap()
            .record(at.duration_since(start).as_nanos() as u64, bytes.len());
        if inspect && at >= next_preview {
            next_preview = at + PREVIEW_INTERVAL;
            let decoder =
                decoder.get_or_insert_with(|| r2r::WrappedNativeMsgUntyped::new_from(&ty).ok());
            let (value, failed) = decode_sample(decoder.as_mut(), &bytes);
            meter
                .lock()
                .unwrap()
                .preview(at, value, failed || decoder.is_none());
        }
    }
}

pub fn probe_domain(domain_id: DomainId, config: ProbeConfig) -> anyhow::Result<DomainProbeResult> {
    std::env::set_var("ROS_DOMAIN_ID", domain_id.to_string());
    let context = r2r::Context::create().context("r2r probe context creation failed")?;
    let probe_name = format!("rostop_domain_probe_{}", std::process::id());
    let mut node =
        r2r::Node::create(context, &probe_name, "").context("r2r probe node creation failed")?;
    let started = Instant::now();
    let mut visible_topics = HashSet::new();
    let mut visible_nodes = HashSet::new();

    while started.elapsed() < config.discovery_window {
        node.spin_once(SPIN_TICK);
        if let Ok(graph) = node.get_topic_names_and_types() {
            for topic in graph.keys() {
                let publishers = node
                    .get_publishers_info_by_topic(topic, false)
                    .unwrap_or_default();
                for publisher in publishers {
                    if publisher.node_name != probe_name {
                        visible_topics.insert(topic.clone());
                        visible_nodes.insert((
                            publisher.node_namespace.clone(),
                            publisher.node_name.clone(),
                        ));
                    }
                }
            }
        }
    }

    Ok(DomainProbeResult {
        protocol_version: DomainProbeResult::PROTOCOL_VERSION,
        domain_id: domain_id.get(),
        visible_topics: visible_topics.len(),
        visible_nodes: visible_nodes.len(),
        discovery_ms: started.elapsed().as_millis() as u64,
    })
}

/// Decode one raw CDR sample into a `DynamicValue`.
///
/// Returns `(DynamicValue::Bytes(len), false)` if no decoder is compiled in
/// for this type (missing type-support — a different error class, not a
/// mismatch). Returns `(DynamicValue::Bytes(len), true)` if a decoder exists
/// but `from_serialized_bytes` / `to_json` fails — the signature of a ROS 2
/// distro or RMW mismatch on the wire. Callers use the boolean to decide
/// whether to emit a `BackendEvent::DecodeFailure`.
fn decode_sample(
    decoder: Option<&mut r2r::WrappedNativeMsgUntyped>,
    bytes: &[u8],
) -> (DynamicValue, bool) {
    match decoder {
        None => (DynamicValue::Bytes(bytes.len()), false),
        Some(d) => {
            if d.from_serialized_bytes(bytes).is_ok() {
                if let Ok(json) = d.to_json() {
                    return (json_to_dynamic(json), false);
                }
            }
            (DynamicValue::Bytes(bytes.len()), true)
        }
    }
}

/// Cutoff above which an all-primitive array is replaced by `ArrayElided`
/// rather than materialised element-by-element.
///
/// A `sensor_msgs/msg/Image` published at 30 Hz has ~2.76 M uint8 elements per
/// frame — fully decoding it produces ~150 MB of `DynamicValue::U64`s every
/// frame and pegs both CPU and RSS. Real diagnostic arrays (LaserScan ranges
/// at ~720–1080, JointState position at <100, transforms list at <20) all sit
/// comfortably below the cutoff, so the user can still drill into them.
const MAX_INLINE_ARRAY_LEN: usize = 4096;

/// Map a `serde_json::Value` produced by `WrappedNativeMsgUntyped::to_json`
/// onto the structural `DynamicValue` shape the inspector renders.
///
/// Large arrays of primitive leaves (e.g. an Image's `data: uint8[]`) are
/// summarised as [`DynamicValue::ArrayElided`] rather than materialised — see
/// [`MAX_INLINE_ARRAY_LEN`].
fn json_to_dynamic(v: serde_json::Value) -> DynamicValue {
    use serde_json::Value;
    match v {
        Value::Null => DynamicValue::Str("null".into()),
        Value::Bool(b) => DynamicValue::Bool(b),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                DynamicValue::I64(i)
            } else if let Some(u) = n.as_u64() {
                DynamicValue::U64(u)
            } else if let Some(f) = n.as_f64() {
                DynamicValue::F64(f)
            } else {
                DynamicValue::Str(n.to_string())
            }
        }
        Value::String(s) => DynamicValue::Str(s),
        Value::Array(items) => {
            if items.len() > MAX_INLINE_ARRAY_LEN && items.iter().all(is_json_leaf_primitive) {
                DynamicValue::ArrayElided(items.len())
            } else {
                DynamicValue::Array(items.into_iter().map(json_to_dynamic).collect())
            }
        }
        Value::Object(map) => DynamicValue::Struct(
            map.into_iter()
                .map(|(k, v)| (k, json_to_dynamic(v)))
                .collect(),
        ),
    }
}

/// True for JSON values that decode to a single scalar `DynamicValue` (i.e.
/// not a struct or array). Used to detect the "huge bulk-data" pattern where
/// every element is a primitive number — characteristic of message fields
/// like `Image::data`, `PointCloud2::data`, or `LaserScan::ranges`.
fn is_json_leaf_primitive(v: &serde_json::Value) -> bool {
    matches!(
        v,
        serde_json::Value::Null
            | serde_json::Value::Bool(_)
            | serde_json::Value::Number(_)
            | serde_json::Value::String(_)
    )
}

/// Pick a subscription QoS that is request-compatible with every observed
/// publisher on a topic. DDS compatibility is "subscriber no stricter than
/// publisher": a BestEffort subscriber accepts both BestEffort and Reliable
/// publishers; a Volatile subscriber accepts both Volatile and TransientLocal
/// publishers. So if *any* publisher uses the weaker policy, the subscriber
/// must drop to that policy or it will silently never match.
///
/// History / depth do not gate matching, so we keep KeepLast with a small
/// depth. Deadline, lifespan, and liveliness are left at default — the
/// inspector is short-lived and read-only, so loose values are fine.
fn derive_compatible_qos(publisher_qos: &[r2r::QosProfile]) -> r2r::QosProfile {
    use r2r::qos::{DurabilityPolicy, ReliabilityPolicy};

    let mut qos = r2r::QosProfile::default();

    let any_best_effort = publisher_qos
        .iter()
        .any(|q| matches!(q.reliability, ReliabilityPolicy::BestEffort));
    qos.reliability = if any_best_effort {
        ReliabilityPolicy::BestEffort
    } else {
        ReliabilityPolicy::Reliable
    };

    let any_volatile = publisher_qos
        .iter()
        .any(|q| matches!(q.durability, DurabilityPolicy::Volatile));
    qos.durability = if any_volatile {
        DurabilityPolicy::Volatile
    } else {
        DurabilityPolicy::TransientLocal
    };

    qos
}

fn qos_from_r2r(q: r2r::QosProfile) -> QosSnapshot {
    use r2r::qos::{DurabilityPolicy, HistoryPolicy, LivelinessPolicy, ReliabilityPolicy};

    let reliability = match q.reliability {
        ReliabilityPolicy::Reliable => ReliabilityKind::Reliable,
        ReliabilityPolicy::BestEffort => ReliabilityKind::BestEffort,
        _ => ReliabilityKind::Unknown,
    };
    let durability = match q.durability {
        DurabilityPolicy::TransientLocal => DurabilityKind::TransientLocal,
        DurabilityPolicy::Volatile => DurabilityKind::Volatile,
        _ => DurabilityKind::Unknown,
    };
    let history = match q.history {
        HistoryPolicy::KeepLast => HistoryKind::KeepLast,
        HistoryPolicy::KeepAll => HistoryKind::KeepAll,
        _ => HistoryKind::Unknown,
    };
    let liveliness = match q.liveliness {
        LivelinessPolicy::Automatic => LivelinessKind::Automatic,
        LivelinessPolicy::ManualByTopic => LivelinessKind::ManualByTopic,
        _ => LivelinessKind::Unknown,
    };

    QosSnapshot {
        reliability,
        durability,
        history,
        depth: q.depth,
        deadline: normalise_duration(q.deadline),
        lifespan: normalise_duration(q.lifespan),
        liveliness,
        liveliness_lease: normalise_duration(q.liveliness_lease_duration),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::{Child, Command, Stdio};

    #[test]
    fn json_to_dynamic_maps_a_joint_state_shape() {
        // Mirrors the `sensor_msgs/msg/JointState` payload reported in the
        // wild: header struct, parallel arrays of names / positions /
        // velocities / efforts. The whole tree must come through as a
        // Struct with nested Arrays — not collapsed into DynamicValue::Bytes.
        let raw = serde_json::json!({
            "header": { "stamp": { "sec": 1, "nanosec": 2 }, "frame_id": "base_link" },
            "name": ["a", "b"],
            "position": [0.1, 0.2],
            "velocity": [-0.001, 0.0],
            "effort": [0.058, -0.012],
        });
        let v = json_to_dynamic(raw);
        let DynamicValue::Struct(fields) = &v else {
            panic!("expected Struct, got {v:?}");
        };
        let keys: Vec<&str> = fields.iter().map(|(k, _)| k.as_str()).collect();
        assert!(keys.contains(&"header"));
        assert!(keys.contains(&"name"));
        assert!(keys.contains(&"position"));
        let position = fields.iter().find(|(k, _)| k == "position").unwrap();
        let DynamicValue::Array(items) = &position.1 else {
            panic!("position should be an array");
        };
        assert_eq!(items.len(), 2);
        assert!(matches!(items[0], DynamicValue::F64(_)));
    }

    #[test]
    fn decode_sample_falls_back_to_bytes_when_no_decoder() {
        let payload = [1u8, 2, 3, 4];
        let (v, failed) = decode_sample(None, &payload);
        assert_eq!(v, DynamicValue::Bytes(4));
        // Missing type-support is a different error class from a distro/RMW
        // mismatch — don't treat it as a decode failure.
        assert!(!failed);
    }

    #[test]
    fn json_to_dynamic_elides_image_sized_byte_array() {
        // sensor_msgs/msg/Image: header + height/width/encoding/step + data[uint8].
        // The `data` field is the dangerous one — for a 720×1280×3 frame that's
        // ~2.76M elements, which would be ~150 MB of DynamicValue::U64 per frame.
        // After elision it must be a single `ArrayElided(len)` summary scalar.
        let big_len = MAX_INLINE_ARRAY_LEN + 10;
        let raw = serde_json::json!({
            "header": { "stamp": { "sec": 1, "nanosec": 2 }, "frame_id": "camera" },
            "height": 720u64,
            "width": 1280u64,
            "encoding": "rgb8",
            "step": 3840u64,
            "data": vec![0u8; big_len],
        });
        let v = json_to_dynamic(raw);
        let DynamicValue::Struct(fields) = &v else {
            panic!("expected Struct, got {v:?}");
        };
        let data = fields
            .iter()
            .find(|(k, _)| k == "data")
            .map(|(_, v)| v)
            .expect("Image has a data field");
        assert_eq!(
            data,
            &DynamicValue::ArrayElided(big_len),
            "data was not elided"
        );
        // The other (small) fields stay fully materialised.
        let header = fields
            .iter()
            .find(|(k, _)| k == "header")
            .map(|(_, v)| v)
            .unwrap();
        assert!(matches!(header, DynamicValue::Struct(_)));
    }

    #[test]
    fn json_to_dynamic_keeps_pointcloud_sized_pointfield_array() {
        // PointCloud2.fields is a struct array of length 4-ish (xyz + intensity).
        // Even at the elision threshold, an array of structs should never be
        // collapsed — the user needs to drill in to inspect individual fields.
        let items: Vec<serde_json::Value> = (0..16)
            .map(|i| serde_json::json!({"name": format!("f{i}"), "offset": i * 4}))
            .collect();
        let v = json_to_dynamic(serde_json::Value::Array(items));
        let DynamicValue::Array(arr) = &v else {
            panic!("expected an Array of structs, got {v:?}");
        };
        assert_eq!(arr.len(), 16);
        assert!(matches!(arr[0], DynamicValue::Struct(_)));
    }

    #[test]
    fn json_to_dynamic_keeps_laserscan_sized_ranges_array() {
        // A 1080-element float32 ranges array is below the cutoff and must
        // stay drillable so the user can confirm a specific beam.
        let ranges: Vec<serde_json::Value> = (0..1080)
            .map(|i| serde_json::json!(i as f64 * 0.01))
            .collect();
        let v = json_to_dynamic(serde_json::Value::Array(ranges));
        let DynamicValue::Array(arr) = &v else {
            panic!("expected an Array, got {v:?}");
        };
        assert_eq!(arr.len(), 1080);
    }

    #[test]
    fn json_to_dynamic_elides_large_float_array() {
        // A wonkily-large LaserScan or pointfield could blow past the cutoff
        // entirely as a flat float array — still primitives, still elide.
        let big_len = MAX_INLINE_ARRAY_LEN * 2;
        let arr: Vec<serde_json::Value> = (0..big_len).map(|_| serde_json::json!(0.0)).collect();
        let v = json_to_dynamic(serde_json::Value::Array(arr));
        assert_eq!(v, DynamicValue::ArrayElided(big_len));
    }

    #[test]
    fn json_to_dynamic_keeps_tf_message_with_many_transforms() {
        // tf2_msgs/msg/TFMessage occasionally publishes hundreds of transforms.
        // They're structs, so they must remain individually drillable.
        let count = MAX_INLINE_ARRAY_LEN / 4;
        let items: Vec<serde_json::Value> = (0..count)
            .map(|i| {
                serde_json::json!({
                    "child_frame_id": format!("link_{i}"),
                    "parent_frame_id": "base_link",
                    "transform": { "translation": { "x": 0.0, "y": 0.0, "z": 0.0 } }
                })
            })
            .collect();
        let v = json_to_dynamic(serde_json::Value::Array(items));
        let DynamicValue::Array(arr) = &v else {
            panic!("transforms should stay an Array, got {v:?}");
        };
        assert_eq!(arr.len(), count);
        assert!(matches!(arr[0], DynamicValue::Struct(_)));
    }

    #[test]
    fn derive_qos_drops_to_best_effort_when_any_publisher_is_best_effort() {
        use r2r::qos::{DurabilityPolicy, ReliabilityPolicy};
        let mut p1 = r2r::QosProfile::default();
        p1.reliability = ReliabilityPolicy::Reliable;
        p1.durability = DurabilityPolicy::Volatile;
        let mut p2 = r2r::QosProfile::default();
        p2.reliability = ReliabilityPolicy::BestEffort;
        p2.durability = DurabilityPolicy::Volatile;
        let q = derive_compatible_qos(&[p1, p2]);
        assert!(matches!(q.reliability, ReliabilityPolicy::BestEffort));
        assert!(matches!(q.durability, DurabilityPolicy::Volatile));
    }

    #[test]
    fn derive_qos_stays_reliable_when_all_publishers_are_reliable() {
        use r2r::qos::{DurabilityPolicy, ReliabilityPolicy};
        let mut p = r2r::QosProfile::default();
        p.reliability = ReliabilityPolicy::Reliable;
        p.durability = DurabilityPolicy::TransientLocal;
        let q = derive_compatible_qos(&[p.clone(), p]);
        assert!(matches!(q.reliability, ReliabilityPolicy::Reliable));
        // All publishers TransientLocal -> subscriber can stay TransientLocal
        // (a TL subscriber matches a TL publisher and gets late-joiner history).
        assert!(matches!(q.durability, DurabilityPolicy::TransientLocal));
    }

    #[test]
    fn derive_qos_drops_to_volatile_when_any_publisher_is_volatile() {
        use r2r::qos::{DurabilityPolicy, ReliabilityPolicy};
        let mut tl = r2r::QosProfile::default();
        tl.durability = DurabilityPolicy::TransientLocal;
        let mut vol = r2r::QosProfile::default();
        vol.durability = DurabilityPolicy::Volatile;
        let q = derive_compatible_qos(&[tl, vol]);
        assert!(matches!(q.durability, DurabilityPolicy::Volatile));
        // All publishers default reliability (Reliable) -> sub stays Reliable.
        assert!(matches!(q.reliability, ReliabilityPolicy::Reliable));
    }

    #[test]
    fn slow_consumer_retains_rates_and_counts_overwritten_previews() {
        let start = Instant::now();
        let mut meter = Ingress::default();
        for index in 0..100 {
            meter.record(index * 10_000_000, 32);
            if index % 10 == 0 {
                meter.preview(start, DynamicValue::Bytes(32), false);
            }
        }
        let Some(BackendEvent::Measurement {
            stats,
            drops,
            sequence,
            preview,
            ..
        }) = meter.drain("/test")
        else {
            panic!("missing measurement");
        };
        assert_eq!(stats.hz(1_000_000_000), 100.0);
        assert_eq!(stats.bps(1_000_000_000), 3200.0);
        assert_eq!((sequence, drops), (100, 9));
        assert!(preview.is_some());
        assert!(meter.drain("/test").is_none());
    }

    #[test]
    fn new_succeeds_and_label_is_live() {
        let backend = LiveBackend::new().expect("LiveBackend::new should succeed");
        assert_eq!(backend.label(), "live");
    }

    /// Kills a child process on drop. Keeps test cleanup robust even on panic.
    struct ProcessGuard(Child);
    impl Drop for ProcessGuard {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    fn spawn_publisher(topic: &str, ty: &str, payload: &str) -> ProcessGuard {
        let child = Command::new("ros2")
            .args(["topic", "pub", "-r", "10", topic, ty, payload])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("ros2 topic pub failed to spawn — is ROS 2 sourced?");
        ProcessGuard(child)
    }

    fn poll_until(
        backend: &mut LiveBackend,
        deadline: Instant,
        mut pred: impl FnMut(&BackendEvent) -> bool,
    ) -> bool {
        while Instant::now() < deadline {
            for ev in backend.poll(Duration::from_millis(200)) {
                if pred(&ev) {
                    return true;
                }
            }
        }
        false
    }

    #[test]
    fn subscribe_emits_sample_events_with_nonzero_bytes() {
        let _pub = spawn_publisher(
            "/rostop_test_samples",
            "std_msgs/msg/String",
            "{data: 'payload-bytes'}",
        );
        let mut backend = LiveBackend::new().expect("LiveBackend new");
        let deadline = Instant::now() + Duration::from_secs(10);
        let discovered = poll_until(&mut backend, deadline, |ev| {
            matches!(ev,
                BackendEvent::Observation { name, state: Observation::Unavailable(_), .. } if name == "/rostop_test_samples"
            )
        });
        assert!(
            discovered,
            "default mode should discover the publisher before measuring it"
        );
        backend.observe(Some("/rostop_test_samples"), false, false);
        let mut saw_bytes = false;
        let mut saw_preview = false;
        let saw_sample = poll_until(&mut backend, deadline, |ev| {
            if let BackendEvent::Measurement {
                name,
                stats,
                preview,
                ..
            } = ev
            {
                if name == "/rostop_test_samples" {
                    saw_bytes |= stats.last_sample_ns().is_some_and(|at| stats.bps(at) > 0.0);
                    saw_preview |= preview.is_some();
                }
            }
            saw_bytes && saw_preview
        });
        assert!(
            saw_sample,
            "did not see a Sample event with bytes > 0 for /rostop_test_samples within 10s"
        );
    }

    #[test]
    fn radar_identifies_a_live_unmeasured_endpoint_pair_with_incompatible_qos() {
        use crate::app::App;
        use crate::radar::{Evidence, Radar};
        use rostop_core::qos_compatibility::QosPolicy;

        let topic = "/rostop_test_radar_qos";
        let ctx = r2r::Context::create().unwrap();
        let mut source = r2r::Node::create(ctx.clone(), "lidar", "/radar_test").unwrap();
        let mut sink = r2r::Node::create(ctx, "mapper", "/radar_test").unwrap();
        let _publisher = source
            .create_publisher::<r2r::std_msgs::msg::String>(
                topic,
                r2r::QosProfile::default().best_effort(),
            )
            .unwrap();
        let _subscriber = sink
            .subscribe::<r2r::std_msgs::msg::String>(topic, r2r::QosProfile::default().reliable())
            .unwrap();
        let mut app = App::new(Box::new(LiveBackend::new().unwrap()));
        app.radar = Some(Radar::default());
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            let events = app.backend.poll(Duration::from_millis(100));
            app.ingest_for_tests(events);
            app.refresh_radar(app.elapsed_ns());
            if app.radar.as_ref().unwrap().findings.iter().any(|f| {
                f.topic == topic
                    && matches!(&f.evidence, Evidence::Qos(m) if m.policy == QosPolicy::Reliability
                    && m.publisher == "/radar_test/lidar" && m.subscriber == "/radar_test/mapper")
            }) {
                assert!(matches!(
                    app.observation.get(topic),
                    Some(Observation::Unavailable(_))
                ));
                return;
            }
        }
        panic!("no reliability mismatch found for the discovered pair on {topic}");
    }

    #[test]
    fn graph_poll_emits_topic_event_for_a_live_publisher() {
        let _pub = spawn_publisher("/rostop_test_graph", "std_msgs/msg/String", "{data: 'hi'}");
        let mut backend = LiveBackend::new().expect("LiveBackend new");
        let deadline = Instant::now() + Duration::from_secs(10);
        let saw_topic = poll_until(&mut backend, deadline, |ev| {
            matches!(
                ev,
                BackendEvent::Topic { name, type_name, .. }
                    if name == "/rostop_test_graph"
                        && type_name == "std_msgs/msg/String"
            )
        });
        assert!(
            saw_topic,
            "did not see Topic event for /rostop_test_graph within 10s"
        );
    }
}
