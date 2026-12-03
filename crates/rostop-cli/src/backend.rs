//! Abstraction over a ROS-graph data source.
//!
//! The TUI talks to a `RosBackend` — never directly to rclrs / ros2 / etc.
//! The default backend is `DemoBackend`, which fabricates a realistic stream
//! of topics, message rates, and field values so `rostop --demo` is useful
//! on any machine (no ROS installation required). A live backend that
//! shells out to `ros2 topic` is provided behind the `live` mode and can be
//! swapped out for a native r2r/rclrs implementation later without touching
//! the UI layer.

use std::time::{Duration, Instant};

use rostop_core::endpoint::EndpointInfo;
use rostop_core::message::DynamicValue;

use crate::domain::DomainId;

/// Observation state from the most recent discovery pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Observation {
    Measured,
    Unavailable(String),
    TypeConflict(String),
}

impl Observation {
    pub fn unavailable_reason(&self) -> Option<&str> {
        match self {
            Self::Measured => None,
            Self::Unavailable(reason) | Self::TypeConflict(reason) => Some(reason),
        }
    }
}

/// Events flowing from the backend into the application state.
#[derive(Debug, Clone)]
pub enum BackendEvent {
    Health(Option<String>),
    Observation {
        name: String,
        state: Observation,
        /// An active subscription was replaced between graph snapshots.
        renewed: bool,
    },
    Measurement {
        name: String,
        stats: rostop_core::stats::TopicStats,
        sequence: u64,
        drops: u64,
        preview: Option<(Instant, DynamicValue)>,
        decode_failed: bool,
    },
    /// A topic was discovered or its type changed.
    Topic {
        name: String,
        type_name: String,
        publishers: u32,
        subscribers: u32,
    },
    /// A topic disappeared from the graph.
    TopicRemoved(String),
    /// A message arrived on `name`. `bytes` is the serialized size.
    Sample {
        name: String,
        bytes: u32,
        value: DynamicValue,
        at: Instant,
    },
    /// A sample arrived but the CDR payload failed to decode against the
    /// type-support compiled into this build. Signature of a ROS 2
    /// distro / RMW mismatch (e.g. a Jazzy-built rostop subscribed to a
    /// Humble peer): the bytes come through, but `from_serialized_bytes`
    /// fails. Emitted at most once per (topic, type_name) so a torrent
    /// of foreign samples doesn't drown the channel.
    DecodeFailure {
        topic: String,
        type_name: String,
    },
    /// Refreshed publisher and subscriber endpoint lists for a topic.
    /// Emitted on the graph-poll cadence (~500 ms); each event replaces
    /// the previously known set for `topic`. `None` means the backend
    /// cannot fetch this list (e.g. r2r 0.9.5 has no public accessor for
    /// the subscriber side); the UI renders that as "(not available)" so
    /// the user knows it's a known limitation, not just an empty graph.
    Endpoints {
        topic: String,
        publishers: Option<Vec<EndpointInfo>>,
        subscribers: Option<Vec<EndpointInfo>>,
    },
}

/// Backend trait — sources of `BackendEvent`s.
pub trait RosBackend: Send {
    fn epoch(&self) -> Option<Instant> {
        None
    }
    fn observe(&mut self, _selected: Option<&str>, _all: bool, _paused: bool) {}
    /// Poll for any new events, returning what is currently available.
    /// Implementations may block up to `budget` if they have nothing to emit.
    fn poll(&mut self, budget: Duration) -> Vec<BackendEvent>;

    /// Human-readable name (shown in the title bar).
    fn label(&self) -> &'static str;

    /// Active ROS domain, when this backend participates in a real DDS graph.
    fn domain_id(&self) -> Option<DomainId> {
        None
    }
}

pub mod demo;

#[cfg(feature = "live")]
pub mod live;
