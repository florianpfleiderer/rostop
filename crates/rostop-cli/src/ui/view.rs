//! ratatui rendering: 3-pane layout (table / inspector / sparklines) + status bar.

use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::symbols;
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Axis, Block, Borders, Cell, Chart, Clear, Dataset, Gauge, GraphType, Paragraph, Row, Table,
};
use ratatui::Frame;
use rostop_core::endpoint::{gid_hex_short, sort_endpoints, EndpointInfo, EndpointSets};
use rostop_core::message::{level_rows, path_segments};
use rostop_core::node_graph::{GraphNode, GraphSide, SelectedTopicGraph};
use rostop_core::registry::SortOrder;

use crate::app::{padded_bounds, App, Focus};
use crate::ui::rows::{fmt_bps, TopicTableRow};

/// How long (whole seconds) a topic must be known in the graph with zero
/// messages before the inspector pane swaps "(no message yet)" for an
/// "(idle — …)" indicator. Picked to be longer than the slowest "normal"
/// topic (≈1 Hz) so we don't flicker on transients but short enough to
/// reassure the user within a few render frames.
const IDLE_THRESHOLD_SECS: u64 = 3;
const GRAPH_ACTIVITY_NS: u64 = 900_000_000;

/// Build the placeholder line shown inside the inspector when the selected
/// topic has no buffered message. Below `IDLE_THRESHOLD_SECS` we keep the
/// original "(no message yet)" copy so transient gaps don't flash an alarming
/// label; at or above the threshold we explain *why* the pane is empty:
/// the subscription is healthy, the topic just isn't publishing.
fn inspector_empty_state(idle_secs: u64, publishers: u32, subscribers: u32) -> String {
    if idle_secs < IDLE_THRESHOLD_SECS {
        "  (no message yet)".to_string()
    } else {
        format!("  (idle — no messages in {idle_secs}s · {publishers} pub / {subscribers} sub)")
    }
}

pub fn render(f: &mut Frame, app: &mut App, rows: &[TopicTableRow]) {
    let area = f.area();
    if app.radar.is_some() {
        super::radar::render(f, app);
        return;
    }
    if app.node_graph_active {
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Min(8), Constraint::Length(1)])
            .split(area);
        render_node_graph(f, chunks[0], app, rows);
        render_status_bar(f, chunks[1], app);
        return;
    }
    if app.fullscreen {
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Min(8), Constraint::Length(1)])
            .split(area);
        render_fullscreen_topic(f, chunks[0], app, rows);
        render_status_bar(f, chunks[1], app);
        if app.domain_scan_view.active {
            render_domain_scan(f, area, app);
        }
        return;
    }
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Min(8),
            Constraint::Length(13),
            Constraint::Length(1),
        ])
        .split(area);
    render_topic_table(f, chunks[0], app, rows);
    render_bottom(f, chunks[1], app, rows);
    render_status_bar(f, chunks[2], app);
    if app.domain_scan_view.active {
        render_domain_scan(f, area, app);
    }
}

fn render_node_graph(f: &mut Frame, area: Rect, app: &App, rows: &[TopicTableRow]) {
    let topic = app.node_graph_topic.as_deref().unwrap_or("(no topic)");
    let Some(row) = rows.iter().find(|row| row.name == topic) else {
        f.render_widget(
            Paragraph::new(vec![
                Line::from(""),
                Line::from(Span::styled(
                    format!("  {topic} disappeared from the live graph"),
                    Style::default()
                        .fg(Color::Yellow)
                        .add_modifier(Modifier::BOLD),
                )),
                Line::from(""),
                Line::from("  Press g or Esc to return"),
            ])
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_style(Style::default().fg(Color::Yellow))
                    .title(" node graph ─ topic unavailable "),
            ),
            area,
        );
        return;
    };

    let topology = SelectedTopicGraph::from_endpoints(app.endpoints.get(topic));
    let activity = app.topic_activity.get(topic).copied().unwrap_or_default();
    let elapsed_ns = app.elapsed_ns();
    let active = activity.last_sample_ns > 0
        && elapsed_ns.saturating_sub(activity.last_sample_ns) <= GRAPH_ACTIVITY_NS;
    let phase = ((elapsed_ns / 80_000_000) + activity.sequence) as usize;
    let status = unmeasured(app, topic).unwrap_or(if active { "TRAFFIC" } else { "IDLE" });
    let status_style = if active {
        Style::default()
            .fg(Color::Black)
            .bg(Color::LightGreen)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(Color::DarkGray)
    };

    let outer = Block::default()
        .borders(Borders::ALL)
        .border_style(
            Style::default()
                .fg(if active {
                    Color::LightGreen
                } else {
                    Color::Cyan
                })
                .add_modifier(Modifier::BOLD),
        )
        .title(Line::from(vec![
            Span::styled(
                " NODE GRAPH ",
                Style::default()
                    .fg(Color::Black)
                    .bg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(format!(" {topic} "), Style::default().fg(Color::Yellow)),
            Span::raw(" "),
            Span::styled(format!(" {status} "), status_style),
        ]));
    let inner = outer.inner(area);
    f.render_widget(outer, area);

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Min(5),
            Constraint::Length(2),
        ])
        .split(inner);

    let publisher_count = side_count(&topology.publishers);
    let subscriber_count = side_count(&topology.subscribers);
    f.render_widget(
        Paragraph::new(vec![
            Line::from(vec![
                Span::styled(
                    format!(" {publisher_count} publishing nodes "),
                    Style::default().fg(Color::LightBlue),
                ),
                Span::styled("  ───────▶  ", flow_style(active)),
                Span::styled(topic.to_string(), Style::default().fg(Color::Yellow)),
                Span::styled("  ───────▶  ", flow_style(active)),
                Span::styled(
                    format!("{subscriber_count} subscribing nodes"),
                    Style::default().fg(Color::LightMagenta),
                ),
            ]),
            Line::from(Span::styled(
                format!(
                    " {}  ·  {}",
                    row.type_name,
                    unmeasured(app, topic).unwrap_or_else(|| traffic_copy(active))
                ),
                Style::default().fg(Color::DarkGray),
            )),
        ]),
        chunks[0],
    );

    render_topology_body(
        f,
        chunks[1],
        &topology.publishers,
        topic,
        &topology.subscribers,
        active,
        phase,
    );
    f.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(
                " Activity is topic-level: candidate paths pulse together",
                Style::default().fg(Color::DarkGray),
            ),
            Span::raw("  ·  "),
            Span::styled(
                "f: endpoint QoS  w: waveform",
                Style::default().fg(Color::Cyan),
            ),
        ]))
        .block(Block::default().borders(Borders::TOP)),
        chunks[2],
    );
}

fn render_topology_body(
    f: &mut Frame,
    area: Rect,
    publishers: &GraphSide,
    topic: &str,
    subscribers: &GraphSide,
    active: bool,
    phase: usize,
) {
    let widths = graph_column_widths(area.width);
    let max_rows = area.height.saturating_sub(3).max(1) as usize;
    let publisher_labels = graph_side_labels(publishers, max_rows, "no publishers");
    let subscriber_labels = graph_side_labels(subscribers, max_rows, "no subscribers");
    let rows = publisher_labels
        .len()
        .max(subscriber_labels.len())
        .max(3)
        .min(max_rows.max(3));
    let center = rows / 2;
    let mut lines = Vec::with_capacity(rows + 2);
    lines.push(Line::from(vec![
        graph_heading(" PUBLISHERS", widths[0], Color::LightBlue),
        graph_heading(" FLOW", widths[1], Color::DarkGray),
        graph_heading(" TOPIC", widths[2], Color::Yellow),
        graph_heading(" FLOW", widths[3], Color::DarkGray),
        graph_heading(" SUBSCRIBERS", widths[4], Color::LightMagenta),
    ]));
    lines.push(Line::from(""));

    for index in 0..rows {
        let publisher = centered_side_label(&publisher_labels, index, rows);
        let subscriber = centered_side_label(&subscriber_labels, index, rows);
        let center_text = match index.cmp(&center) {
            std::cmp::Ordering::Less if index + 1 == center => centered("┌ TOPIC ┐", widths[2]),
            std::cmp::Ordering::Equal => centered(topic, widths[2]),
            std::cmp::Ordering::Greater if index == center + 1 => centered("└───────┘", widths[2]),
            _ => centered("│", widths[2]),
        };
        lines.push(Line::from(vec![
            Span::styled(
                padded(publisher, widths[0], false),
                Style::default().fg(Color::LightBlue),
            ),
            Span::styled(
                edge(widths[1], !publisher.is_empty(), active, phase + index),
                flow_style(active && !publisher.is_empty()),
            ),
            Span::styled(
                center_text,
                if index == center {
                    Style::default()
                        .fg(Color::Black)
                        .bg(Color::Yellow)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(Color::Yellow)
                },
            ),
            Span::styled(
                edge(widths[3], !subscriber.is_empty(), active, phase + index + 3),
                flow_style(active && !subscriber.is_empty()),
            ),
            Span::styled(
                padded(subscriber, widths[4], true),
                Style::default().fg(Color::LightMagenta),
            ),
        ]));
    }
    f.render_widget(Paragraph::new(lines), area);
}

fn centered_side_label(labels: &[String], index: usize, rows: usize) -> &str {
    let offset = rows.saturating_sub(labels.len()) / 2;
    index
        .checked_sub(offset)
        .and_then(|label_index| labels.get(label_index))
        .map(String::as_str)
        .unwrap_or("")
}

fn graph_column_widths(width: u16) -> [usize; 5] {
    let width = width as usize;
    let edge = (width / 9).max(4);
    let topic = (width / 5).max(12);
    let remaining = width.saturating_sub(edge * 2 + topic);
    let left = remaining / 2;
    [left, edge, topic, edge, remaining.saturating_sub(left)]
}

fn graph_side_labels(side: &GraphSide, max_rows: usize, empty: &str) -> Vec<String> {
    match side {
        GraphSide::Unavailable => vec!["(not available)".into()],
        GraphSide::Known(nodes) if nodes.is_empty() => vec![format!("({empty})")],
        GraphSide::Known(nodes) => bounded_node_labels(nodes, max_rows),
    }
}

fn bounded_node_labels(nodes: &[GraphNode], max_rows: usize) -> Vec<String> {
    let overflow = nodes.len() > max_rows;
    let visible = if overflow {
        max_rows.saturating_sub(1)
    } else {
        max_rows
    };
    let mut labels: Vec<_> = nodes
        .iter()
        .take(visible)
        .map(|node| {
            let suffix = if node.endpoint_count > 1 {
                format!(" ×{}", node.endpoint_count)
            } else {
                String::new()
            };
            format!("● {}{suffix}", node.fully_qualified_name())
        })
        .collect();
    if overflow {
        labels.push(format!("  +{} more", nodes.len() - visible));
    }
    labels
}

fn side_count(side: &GraphSide) -> String {
    match side.nodes() {
        Some(nodes) => nodes.len().to_string(),
        None => "?".into(),
    }
}

fn traffic_copy(active: bool) -> &'static str {
    if active {
        "samples flowing now"
    } else {
        "topology live, topic currently idle"
    }
}

fn flow_style(active: bool) -> Style {
    if active {
        Style::default()
            .fg(Color::LightGreen)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(Color::DarkGray)
    }
}

fn edge(width: usize, present: bool, active: bool, phase: usize) -> String {
    if width == 0 || !present {
        return " ".repeat(width);
    }
    let mut chars = vec!['─'; width];
    if width > 1 {
        chars[width - 1] = '▶';
    }
    if active && width > 2 {
        chars[phase % (width - 1)] = '◆';
    }
    chars.into_iter().collect()
}

fn graph_heading(label: &str, width: usize, color: Color) -> Span<'static> {
    Span::styled(
        padded(label, width, true),
        Style::default().fg(color).add_modifier(Modifier::BOLD),
    )
}

fn centered(value: &str, width: usize) -> String {
    let value = truncate(value, width);
    let left = width.saturating_sub(value.chars().count()) / 2;
    format!(
        "{}{}{}",
        " ".repeat(left),
        value,
        " ".repeat(width.saturating_sub(left + value.chars().count()))
    )
}

fn padded(value: &str, width: usize, right_align: bool) -> String {
    let value = truncate(value, width);
    let pad = width.saturating_sub(value.chars().count());
    if right_align {
        format!("{}{}", " ".repeat(pad), value)
    } else {
        format!("{}{}", value, " ".repeat(pad))
    }
}

fn truncate(value: &str, width: usize) -> String {
    if value.chars().count() <= width {
        return value.to_string();
    }
    if width <= 1 {
        return "…".chars().take(width).collect();
    }
    value
        .chars()
        .take(width - 1)
        .chain(std::iter::once('…'))
        .collect()
}

fn render_domain_scan(f: &mut Frame, area: Rect, app: &App) {
    let width = area.width.saturating_sub(8).min(72);
    let height = area.height.saturating_sub(6).min(22);
    let modal = Rect::new(
        area.x + area.width.saturating_sub(width) / 2,
        area.y + area.height.saturating_sub(height) / 2,
        width,
        height,
    );
    f.render_widget(Clear, modal);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(
            Style::default()
                .fg(Color::Yellow)
                .add_modifier(Modifier::BOLD),
        )
        .title(" visible ROS domains ");
    let inner = block.inner(modal);
    f.render_widget(block, modal);
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(2),
            Constraint::Length(1),
            Constraint::Min(3),
            Constraint::Length(2),
        ])
        .split(inner);

    let ratio = if app.domain_scan_view.total == 0 {
        0.0
    } else {
        app.domain_scan_view.completed as f64 / app.domain_scan_view.total as f64
    };
    let label = if app.domain_scan_view.finished {
        format!(
            "complete · {} visible · {} failed",
            app.domain_scan_view.visible.len(),
            app.domain_scan_view.failures.len()
        )
    } else {
        format!(
            "probing {} / {} · {} complete",
            app.domain_scan_view.started,
            app.domain_scan_view.total,
            app.domain_scan_view.completed
        )
    };
    f.render_widget(
        Gauge::default()
            .gauge_style(Style::default().fg(Color::Cyan))
            .ratio(ratio.clamp(0.0, 1.0))
            .label(label),
        chunks[0],
    );

    f.render_widget(
        Paragraph::new(" DOMAIN   TOPICS   NODES   DISCOVERY")
            .style(Style::default().fg(Color::DarkGray)),
        chunks[1],
    );
    let lines = if app.domain_scan_view.visible.is_empty() {
        vec![Line::from(Span::styled(
            if app.domain_scan_view.finished {
                "  (no visible peer domains in the scanned range)"
            } else {
                "  waiting for DDS discovery…"
            },
            Style::default().fg(Color::DarkGray),
        ))]
    } else {
        app.domain_scan_view
            .visible
            .iter()
            .map(|result| {
                Line::from(vec![
                    Span::styled(
                        format!(" {:>5}", result.domain_id),
                        Style::default().fg(Color::Yellow),
                    ),
                    Span::styled(
                        format!("   {:>6}", result.visible_topics),
                        Style::default().fg(Color::Cyan),
                    ),
                    Span::styled(
                        format!("   {:>5}", result.visible_nodes),
                        Style::default().fg(Color::Green),
                    ),
                    Span::styled(
                        format!("   {:>6} ms", result.discovery_ms),
                        Style::default().fg(Color::DarkGray),
                    ),
                ])
            })
            .collect()
    };
    f.render_widget(Paragraph::new(lines), chunks[2]);
    f.render_widget(
        Paragraph::new("Scans domains 0–10 plus the current domain · D/Esc: close")
            .style(Style::default().fg(Color::DarkGray)),
        chunks[3],
    );
}

fn render_fullscreen_topic(f: &mut Frame, area: Rect, app: &App, rows: &[TopicTableRow]) {
    let Some(row) = rows.get(app.selected) else {
        // Registry emptied out from under us — fall through to a stub
        // panel rather than panicking. Esc will land the user back on
        // the table.
        let block = Block::default()
            .borders(Borders::ALL)
            .title(" focus ─ (no topic) ");
        f.render_widget(
            Paragraph::new(Line::from("  (the selected topic disappeared — press Esc)"))
                .block(block),
            area,
        );
        return;
    };

    if app.scope.active {
        render_scope(f, area, app, row);
        return;
    }

    let title = format!(
        " focus ─ {} ─ {} ─ {}+{} ",
        row.name,
        row.type_name,
        option_env!("ROSTOP_TARGET_DISTRO").unwrap_or("?"),
        option_env!("ROSTOP_TARGET_RMW").unwrap_or("?"),
    );

    let outer = Block::default()
        .borders(Borders::ALL)
        .border_style(border_style(true))
        .title(title);
    let inner = outer.inner(area);
    f.render_widget(outer, area);

    // Metrics strip, then publisher/subscriber lists, then the message tree.
    // Endpoint section height is bounded so a pathological topic with dozens
    // of endpoints can't squeeze the message tree out of view.
    let endpoints = app.endpoints.get(&row.name);
    let endpoints_height = endpoint_section_height(endpoints).min(inner.height.saturating_sub(9));
    let layout = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(6),
            Constraint::Length(endpoints_height),
            Constraint::Min(1),
        ])
        .split(inner);

    render_fullscreen_metrics(f, layout[0], app, row);
    render_fullscreen_endpoints(f, layout[1], endpoints);
    render_fullscreen_message_tree(f, layout[2], app, &row.name);
}

fn render_scope(f: &mut Frame, area: Rect, app: &App, row: &TopicTableRow) {
    let field = app.scope.field_label();
    let window_secs = app.scope.window.as_secs_f64();
    let now = std::time::Instant::now();
    let stats = app.scope.series.stats(now, app.scope.window);
    let bounds = app
        .scope
        .locked_y
        .or_else(|| stats.map(|stats| padded_bounds(stats.min, stats.max)))
        .unwrap_or((-1.0, 1.0));
    let plot_width = area.width.saturating_sub(12) as usize;
    let points = app
        .scope
        .series
        .plot_points(now, app.scope.window, plot_width);

    let outer = Block::default()
        .borders(Borders::ALL)
        .border_style(
            Style::default()
                .fg(Color::LightCyan)
                .add_modifier(Modifier::BOLD),
        )
        .title(Line::from(vec![
            Span::styled(
                " waveform ",
                Style::default().fg(Color::Black).bg(Color::Cyan),
            ),
            Span::styled(row.name.clone(), Style::default().fg(Color::Yellow)),
            Span::raw(" ─ "),
            Span::styled(field.clone(), Style::default().fg(Color::LightCyan)),
            Span::raw(" "),
        ]));
    let inner = outer.inner(area);
    f.render_widget(outer, area);

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(3), Constraint::Min(4)])
        .split(inner);

    let (current, min, max, mean) = stats
        .map(|stats| (stats.current, stats.min, stats.max, stats.mean))
        .unwrap_or((0.0, 0.0, 0.0, 0.0));
    let lock = if app.scope.locked_y.is_some() {
        "LOCKED"
    } else {
        "AUTO"
    };
    let summary = vec![
        Line::from(vec![
            metric("NOW", current, Color::Yellow),
            Span::raw("    "),
            metric("MIN", min, Color::Blue),
            Span::raw("    "),
            metric("MAX", max, Color::Magenta),
            Span::raw("    "),
            metric("MEAN", mean, Color::Green),
        ]),
        Line::from(vec![
            Span::styled(
                format!(" {window_secs:>4.0}s window "),
                Style::default().fg(Color::Black).bg(Color::DarkGray),
            ),
            Span::raw("  "),
            Span::styled(
                format!(" Y {lock} "),
                if app.scope.locked_y.is_some() {
                    Style::default().fg(Color::Black).bg(Color::Yellow)
                } else {
                    Style::default().fg(Color::Black).bg(Color::Green)
                },
            ),
            Span::raw(format!(
                "  field {}/{}",
                app.scope.selected_field.saturating_add(1),
                app.scope.fields.len()
            )),
        ]),
    ];
    f.render_widget(Paragraph::new(summary), chunks[0]);

    if points.is_empty() {
        f.render_widget(
            Paragraph::new(vec![
                Line::from(""),
                Line::from(Span::styled(
                    if app.scope.fields.is_empty() {
                        "  No numeric fields in this message"
                    } else {
                        "  Collecting samples…"
                    },
                    Style::default().fg(Color::DarkGray),
                )),
            ])
            .block(Block::default().borders(Borders::TOP)),
            chunks[1],
        );
        return;
    }

    let datasets = vec![Dataset::default()
        .name(field)
        .marker(symbols::Marker::Braille)
        .graph_type(GraphType::Line)
        .style(
            Style::default()
                .fg(Color::LightCyan)
                .add_modifier(Modifier::BOLD),
        )
        .data(&points)];
    let chart = Chart::new(datasets)
        .block(
            Block::default()
                .borders(Borders::TOP)
                .border_style(Style::default().fg(Color::DarkGray)),
        )
        .x_axis(
            Axis::default()
                .style(Style::default().fg(Color::DarkGray))
                .bounds([-window_secs, 0.0])
                .labels(vec![
                    Span::raw(format!("-{window_secs:.0}s")),
                    Span::raw(format!("-{:.0}s", window_secs / 2.0)),
                    Span::raw("now"),
                ]),
        )
        .y_axis(
            Axis::default()
                .style(Style::default().fg(Color::DarkGray))
                .bounds([bounds.0, bounds.1])
                .labels(vec![
                    Span::raw(format_value(bounds.0)),
                    Span::raw(format_value((bounds.0 + bounds.1) / 2.0)),
                    Span::raw(format_value(bounds.1)),
                ]),
        );
    f.render_widget(chart, chunks[1]);
}

fn metric(label: &'static str, value: f64, color: Color) -> Span<'static> {
    Span::styled(
        format!(" {label} {} ", format_value(value)),
        Style::default()
            .fg(Color::Black)
            .bg(color)
            .add_modifier(Modifier::BOLD),
    )
}

fn format_value(value: f64) -> String {
    let magnitude = value.abs();
    if magnitude >= 100_000.0 || (magnitude > 0.0 && magnitude < 0.001) {
        format!("{value:.2e}")
    } else if magnitude >= 100.0 {
        format!("{value:.1}")
    } else {
        format!("{value:.3}")
    }
}

/// Per-section row cap. Each endpoint takes 2 lines (header + qos detail).
/// A pathological topic with many endpoints will show a "+N more" footer.
const MAX_ENDPOINT_ROWS: usize = 6;

fn endpoint_section_height(endpoints: Option<&EndpointSets>) -> u16 {
    let (pubs, subs): (Option<usize>, Option<usize>) = match endpoints {
        Some((p, s)) => (p.as_ref().map(Vec::len), s.as_ref().map(Vec::len)),
        None => (None, None),
    };
    let mut h = 0usize;
    for slot in [pubs, subs] {
        h += 1; // section heading
        match slot {
            None => h += 1,    // "(not available)" placeholder
            Some(0) => h += 1, // "(none)" placeholder
            Some(n) => {
                h += n.min(MAX_ENDPOINT_ROWS) * 2;
                if n > MAX_ENDPOINT_ROWS {
                    h += 1; // "+N more" footer
                }
            }
        }
    }
    h as u16
}

fn render_fullscreen_endpoints(f: &mut Frame, area: Rect, endpoints: Option<&EndpointSets>) {
    let mut lines: Vec<Line> = Vec::new();

    let (pubs, subs): (Option<Vec<EndpointInfo>>, Option<Vec<EndpointInfo>>) = match endpoints {
        Some((p, s)) => {
            let mut p = p.clone();
            let mut s = s.clone();
            if let Some(v) = &mut p {
                sort_endpoints(v);
            }
            if let Some(v) = &mut s {
                sort_endpoints(v);
            }
            (p, s)
        }
        None => (None, None),
    };

    let max_rows = if area.height >= endpoint_section_height(endpoints) {
        MAX_ENDPOINT_ROWS
    } else {
        (area.height as usize).saturating_sub(4) / 4
    };
    push_endpoint_section(&mut lines, "PUBLISHERS", pubs.as_deref(), max_rows);
    push_endpoint_section(&mut lines, "SUBSCRIBERS", subs.as_deref(), max_rows);

    f.render_widget(Paragraph::new(lines), area);
}

fn push_endpoint_section(
    lines: &mut Vec<Line<'_>>,
    title: &'static str,
    items: Option<&[EndpointInfo]>,
    max_rows: usize,
) {
    lines.push(Line::from(Span::styled(
        title,
        Style::default()
            .fg(Color::Cyan)
            .add_modifier(Modifier::BOLD),
    )));
    let items = match items {
        None => {
            lines.push(Line::from(Span::styled(
                "  (not available)",
                Style::default().fg(Color::DarkGray),
            )));
            return;
        }
        Some(items) => items,
    };
    if items.is_empty() {
        lines.push(Line::from(Span::styled(
            "  (none)",
            Style::default().fg(Color::DarkGray),
        )));
        return;
    }
    let yellow = Style::default().fg(Color::Yellow);
    let dim = Style::default().fg(Color::DarkGray);
    for ep in items.iter().take(max_rows) {
        let ns = if ep.node_namespace == "/" {
            String::new()
        } else {
            format!(" ({})", ep.node_namespace)
        };
        lines.push(Line::from(vec![
            Span::raw("  "),
            Span::styled(ep.node_name.clone(), yellow),
            Span::styled(ns, dim),
            Span::raw("  "),
            Span::styled(
                format!(
                    "{}/{}  {}",
                    ep.qos.reliability.as_str(),
                    ep.qos.durability.as_str(),
                    ep.qos.history_display()
                ),
                Style::default().fg(Color::Green),
            ),
        ]));
        lines.push(Line::from(vec![
            Span::raw("    "),
            Span::styled(
                format!(
                    "liveliness {}   gid {}",
                    ep.qos.liveliness.as_str(),
                    gid_hex_short(&ep.endpoint_gid),
                ),
                dim,
            ),
        ]));
    }
    if items.len() > max_rows {
        lines.push(Line::from(Span::styled(
            format!("  +{} more", items.len() - max_rows),
            dim,
        )));
    }
}

fn endpoint_counts(app: &App, row: &TopicTableRow) -> String {
    if let Some((publishers, subscribers)) = app.endpoints.get(&row.name) {
        let count = |side: &Option<Vec<EndpointInfo>>| {
            side.as_ref()
                .map_or_else(|| "?".into(), |v| v.len().to_string())
        };
        format!("{}/{}", count(publishers), count(subscribers))
    } else {
        format!("{}/{}", row.publishers, row.subscribers)
    }
}

fn unmeasured<'a>(app: &'a App, name: &str) -> Option<&'a str> {
    app.observation
        .get(name)
        .and_then(crate::backend::Observation::unavailable_reason)
}

fn render_fullscreen_metrics(f: &mut Frame, area: Rect, app: &App, row: &TopicTableRow) {
    if let Some(status) = unmeasured(app, &row.name) {
        f.render_widget(Paragraph::new(status), area);
        return;
    }
    // Sparklines are wider than in the side panel — eat ~half the row.
    let hz_spark = app
        .hz_sparks
        .get(&row.name)
        .map(|s| s.render())
        .unwrap_or_else(|| " ".repeat(28));
    let bw_spark = app
        .bw_sparks
        .get(&row.name)
        .map(|s| s.render())
        .unwrap_or_else(|| " ".repeat(28));

    let yellow = Style::default().fg(Color::Yellow);
    let lines = vec![
        Line::from(vec![
            Span::styled("HZ      ", Style::default().fg(Color::Cyan)),
            Span::styled(format!("{:>8.1}", row.hz), yellow),
            Span::raw("   "),
            Span::styled(hz_spark, Style::default().fg(Color::Cyan)),
        ]),
        Line::from(vec![
            Span::styled("BW      ", Style::default().fg(Color::Magenta)),
            Span::styled(format!("{:>8}", fmt_bps(row.bps)), yellow),
            Span::raw("   "),
            Span::styled(bw_spark, Style::default().fg(Color::Magenta)),
        ]),
        Line::from(vec![
            Span::styled("JIT     ", Style::default().fg(Color::Blue)),
            Span::styled(format!("{:>5.1} ms", row.jitter_ms), yellow),
        ]),
        Line::from(vec![
            Span::styled("PUB/SUB ", Style::default().fg(Color::Green)),
            Span::styled(endpoint_counts(app, row), yellow),
        ]),
        Line::from(vec![
            Span::styled("IDLE    ", Style::default().fg(Color::DarkGray)),
            Span::styled(format!("{} s", row.idle_secs), yellow),
            Span::raw(format!(
                "   preview drops {}",
                app.preview_drops.get(&row.name).unwrap_or(&0)
            )),
        ]),
    ];
    f.render_widget(Paragraph::new(lines), area);
}

fn render_fullscreen_message_tree(f: &mut Frame, area: Rect, app: &App, topic_name: &str) {
    let block = Block::default()
        .borders(Borders::TOP)
        .border_style(Style::default().fg(Color::DarkGray))
        .title(Line::from(vec![
            Span::styled(" message", Style::default().fg(Color::Cyan)),
            Span::raw(" "),
            {
                let message = app.last_message.get(topic_name);
                if let Some(msg) = message {
                    let segs = path_segments(msg, &app.inspector_path);
                    if segs.is_empty() {
                        Span::raw("")
                    } else {
                        Span::styled(
                            format!("> {} ", segs.join(" > ")),
                            Style::default().fg(Color::DarkGray),
                        )
                    }
                } else {
                    Span::raw("")
                }
            },
        ]));
    let inner = block.inner(area);
    f.render_widget(block, area);

    let message = app.last_message.get(topic_name);
    let lines: Vec<Line> = match message {
        Some(value) => {
            let level = level_rows(value, &app.inspector_path);
            if level.is_empty() {
                vec![Line::from(Span::styled(
                    "  (no fields at this level)",
                    Style::default().fg(Color::DarkGray),
                ))]
            } else {
                level
                    .into_iter()
                    .enumerate()
                    .map(|(i, r)| render_level_line(i, r, true, app.inspector_selected))
                    .collect()
            }
        }
        None => vec![Line::from(Span::styled(
            "  (no message yet)",
            Style::default().fg(Color::DarkGray),
        ))],
    };
    f.render_widget(Paragraph::new(lines), inner);
}

fn render_topic_table(f: &mut Frame, area: Rect, app: &mut App, rows: &[TopicTableRow]) {
    let header = Row::new([
        Cell::from(" TOPIC"),
        Cell::from("HZ"),
        Cell::from("BW"),
        Cell::from("JIT(ms)"),
        Cell::from("TYPE"),
        Cell::from("P/S"),
    ])
    .style(Style::default().fg(Color::Black).bg(Color::Cyan))
    .height(1);

    let focused = app.focus == Focus::Topics;
    let table_rows: Vec<Row> = rows
        .iter()
        .enumerate()
        .map(|(i, r)| {
            let selected = i == app.selected;
            let style = if selected && focused {
                Style::default()
                    .fg(Color::Black)
                    .bg(Color::Yellow)
                    .add_modifier(Modifier::BOLD)
            } else if selected {
                // Dim cursor so the user still sees where they are when focus
                // is in the inspector pane.
                Style::default()
                    .fg(Color::Black)
                    .bg(Color::DarkGray)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default()
            };
            let pointer = if selected { "▸ " } else { "  " };
            let measured = unmeasured(app, &r.name).is_none();
            let metric = |text| if measured { text } else { "—".into() };
            Row::new([
                Cell::from(format!("{pointer}{}", r.name)),
                Cell::from(metric(format!("{:>6.1}", r.hz))),
                Cell::from(metric(format!("{:>9}", fmt_bps(r.bps)))),
                Cell::from(metric(format!("{:>6.1}", r.jitter_ms))),
                Cell::from(r.type_name.clone()),
                Cell::from(endpoint_counts(app, r)),
            ])
            .style(style)
        })
        .collect();

    let widths = [
        Constraint::Length(30),
        Constraint::Length(8),
        Constraint::Length(11),
        Constraint::Length(8),
        Constraint::Min(20),
        Constraint::Length(6),
    ];
    let table = Table::new(table_rows, widths).header(header).block(
        Block::default()
            .borders(Borders::ALL)
            .border_style(border_style(focused))
            .title(format!(
                " rostop ─ {}{} ─ {} topics ",
                app.backend.label(),
                app.backend
                    .domain_id()
                    .map(|domain| format!(" ─ domain {domain}"))
                    .unwrap_or_default(),
                rows.len()
            )),
    );
    // Stateful render so the viewport auto-scrolls to keep the selected row
    // visible. Without this, `j`/`G` past the table area moves `app.selected`
    // off-screen and the highlight effectively disappears.
    if rows.is_empty() {
        app.topic_table_state.select(None);
    } else {
        app.topic_table_state.select(Some(app.selected));
    }
    f.render_stateful_widget(table, area, &mut app.topic_table_state);
}

fn border_style(focused: bool) -> Style {
    if focused {
        Style::default()
            .fg(Color::Yellow)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(Color::DarkGray)
    }
}

fn render_bottom(f: &mut Frame, area: Rect, app: &App, rows: &[TopicTableRow]) {
    let chunks = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(60), Constraint::Percentage(40)])
        .split(area);
    render_inspector(f, chunks[0], app, rows);
    render_sparklines(f, chunks[1], app, rows);
}

fn render_inspector(f: &mut Frame, area: Rect, app: &App, rows: &[TopicTableRow]) {
    let focused = app.focus == Focus::Inspector;
    let selected_row = rows.get(app.selected);
    let selected_name = selected_row.map(|r| r.name.clone());
    let message = selected_name.as_ref().and_then(|n| app.last_message.get(n));

    let breadcrumb = match (&selected_name, message) {
        (Some(n), Some(msg)) => {
            let segs = path_segments(msg, &app.inspector_path);
            if segs.is_empty() {
                format!(" inspector ─ {n} ")
            } else {
                format!(" inspector ─ {n} > {} ", segs.join(" > "))
            }
        }
        (Some(n), None) => format!(" inspector ─ {n} "),
        _ => " inspector ".into(),
    };

    let lines: Vec<Line> = match message {
        Some(value) => {
            let level = level_rows(value, &app.inspector_path);
            if level.is_empty() {
                vec![Line::from(Span::styled(
                    "  (no fields at this level)",
                    Style::default().fg(Color::DarkGray),
                ))]
            } else {
                level
                    .into_iter()
                    .enumerate()
                    .map(|(i, r)| render_level_line(i, r, focused, app.inspector_selected))
                    .collect()
            }
        }
        None => {
            let text = match selected_row {
                Some(r) if unmeasured(app, &r.name).is_some() => {
                    unmeasured(app, &r.name).unwrap().to_string()
                }
                Some(r) if app.observation.contains_key(&r.name) => {
                    format!("  Awaiting preview · pub/sub {}", endpoint_counts(app, r))
                }
                Some(r) => inspector_empty_state(r.idle_secs, r.publishers, r.subscribers),
                None => "  (no message yet)".to_string(),
            };
            vec![Line::from(Span::styled(
                text,
                Style::default().fg(Color::DarkGray),
            ))]
        }
    };
    let para = Paragraph::new(lines).block(
        Block::default()
            .borders(Borders::ALL)
            .border_style(border_style(focused))
            .title(breadcrumb),
    );
    f.render_widget(para, area);
}

fn render_level_line(
    i: usize,
    r: rostop_core::message::LevelRow,
    focused: bool,
    selected: usize,
) -> Line<'static> {
    let is_sel = i == selected;
    let bullet = if r.has_children { "▸" } else { "·" };
    let mut name_style = if r.has_children {
        Style::default()
            .fg(Color::Cyan)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(Color::White)
    };
    let mut value_style = Style::default().fg(Color::Green);
    let mut bullet_style = Style::default().fg(Color::DarkGray);
    if is_sel && focused {
        let sel = Style::default()
            .fg(Color::Black)
            .bg(Color::Yellow)
            .add_modifier(Modifier::BOLD);
        name_style = sel;
        value_style = sel;
        bullet_style = sel;
    } else if is_sel {
        let dim = Style::default()
            .fg(Color::Black)
            .bg(Color::DarkGray)
            .add_modifier(Modifier::BOLD);
        name_style = dim;
        value_style = dim;
        bullet_style = dim;
    }
    let mut spans = vec![
        Span::styled(format!(" {bullet} "), bullet_style),
        Span::styled(r.name, name_style),
    ];
    if !r.value_text.is_empty() {
        spans.push(Span::styled(": ", value_style));
        spans.push(Span::styled(r.value_text, value_style));
    }
    Line::from(spans)
}

fn render_sparklines(f: &mut Frame, area: Rect, app: &App, rows: &[TopicTableRow]) {
    let selected = rows.get(app.selected);
    let title = match selected {
        Some(r) => format!(" rates ─ {} ", r.name),
        None => " rates ".into(),
    };
    let mut lines: Vec<Line<'static>> = Vec::new();
    if let Some(status) = selected.and_then(|r| unmeasured(app, &r.name)) {
        lines.push(Line::from(status.to_string()));
    } else if let Some(r) = selected {
        let hz_spark = app
            .hz_sparks
            .get(&r.name)
            .map(|s| s.render())
            .unwrap_or_else(|| " ".repeat(28));
        let bw_spark = app
            .bw_sparks
            .get(&r.name)
            .map(|s| s.render())
            .unwrap_or_else(|| " ".repeat(28));
        lines.push(Line::from(vec![
            Span::styled("Hz     ", Style::default().fg(Color::Cyan)),
            Span::styled(format!("{:>6.1}", r.hz), Style::default().fg(Color::Yellow)),
            Span::raw("  "),
            Span::styled(hz_spark, Style::default().fg(Color::Cyan)),
        ]));
        lines.push(Line::from(vec![
            Span::styled("BW     ", Style::default().fg(Color::Magenta)),
            Span::styled(
                format!("{:>9}", fmt_bps(r.bps)),
                Style::default().fg(Color::Yellow),
            ),
            Span::raw("  "),
            Span::styled(bw_spark, Style::default().fg(Color::Magenta)),
        ]));
        lines.push(Line::from(vec![
            Span::styled("JIT    ", Style::default().fg(Color::Blue)),
            Span::styled(
                format!("{:>6.1} ms", r.jitter_ms),
                Style::default().fg(Color::Yellow),
            ),
        ]));
        lines.push(Line::from(vec![
            Span::styled("PUB/SUB ", Style::default().fg(Color::Green)),
            Span::styled(endpoint_counts(app, r), Style::default().fg(Color::Yellow)),
        ]));
        lines.push(Line::from(format!(
            "Preview drops: {}",
            app.preview_drops.get(&r.name).unwrap_or(&0)
        )));
        lines.push(Line::from(vec![Span::styled(
            "(sparklines auto-scale to the highest sample in the window)",
            Style::default().fg(Color::DarkGray),
        )]));
    } else {
        lines.push(Line::from("(no topic selected)"));
    }
    let para = Paragraph::new(lines).block(Block::default().borders(Borders::ALL).title(title));
    f.render_widget(para, area);
}

fn render_status_bar(f: &mut Frame, area: Rect, app: &App) {
    let mode = if app.node_graph_active {
        "[GRAPH]".to_string()
    } else if app.scope.active {
        "[SCOPE]".to_string()
    } else if app.fullscreen {
        "[FOCUS]".to_string()
    } else if app.paused {
        "[PAUSED]".to_string()
    } else {
        format!("[{}]", app.backend.label().to_uppercase())
    };
    // Filled triangles follow the htop / `top` convention: ▼ for Descending
    // (high values flow downward — i.e. listed first) and ▲ for Ascending.
    // Tight enough to keep the status bar readable in 80-column terminals
    // and crisper than ↑/↓ arrows in low-quality terminal fonts.
    let arrow = match app.sort_order {
        SortOrder::Ascending => "▲",
        SortOrder::Descending => "▼",
    };
    let sort = format!("sort:{:?}{arrow}", app.sort_key);
    let help = if app.node_graph_active {
        "p:pause  g/Esc:back  q:quit"
    } else if app.scope.active {
        "Tab:field  +/-:window  0:reset  a:auto/lock  p:pause  w/Esc:back  q:quit"
    } else if app.fullscreen {
        "j/k:move  l/Enter:drill-in  h:drill-out  g:graph  w:waveform  f/Esc:back  q:quit"
    } else {
        match app.focus {
            Focus::Topics => {
                "j/k:move  H:radar  l:inspect  f:focus  g:graph  w:waveform  D:domains  s:sort  p:pause  q:quit"
            }
            Focus::Inspector => "j/k:move  l:drill-in  h:drill-out/back  p:pause  q:quit",
        }
    };
    let mut spans = vec![
        Span::styled(
            mode,
            Style::default()
                .fg(Color::Black)
                .bg(Color::Green)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw("  "),
        Span::styled(sort, Style::default().fg(Color::Cyan)),
        Span::raw("   "),
        Span::styled(help, Style::default().fg(Color::DarkGray)),
    ];
    if let Some(notice) = app.backend_health.as_deref().or(app.notice.as_deref()) {
        spans.insert(
            1,
            Span::styled(
                notice.to_string(),
                Style::default()
                    .fg(Color::Black)
                    .bg(Color::Yellow)
                    .add_modifier(Modifier::BOLD),
            ),
        );
    }
    f.render_widget(Paragraph::new(Line::from(spans)), area);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_state_under_threshold_returns_no_message_yet() {
        // 0 .. IDLE_THRESHOLD_SECS-1 should still show the original copy.
        for idle in 0..IDLE_THRESHOLD_SECS {
            assert_eq!(
                inspector_empty_state(idle, 1, 0),
                "  (no message yet)",
                "idle={idle} below threshold should show no-message-yet"
            );
        }
    }

    #[test]
    fn empty_state_at_or_above_threshold_returns_idle_indicator() {
        let s = inspector_empty_state(IDLE_THRESHOLD_SECS, 1, 0);
        assert!(s.contains("idle"), "expected idle indicator, got: {s}");
        assert!(s.contains(&format!("{IDLE_THRESHOLD_SECS}s")));
        assert!(s.contains("1 pub"));
        assert!(s.contains("0 sub"));
    }

    #[test]
    fn empty_state_renders_arbitrary_pub_sub_counts() {
        let s = inspector_empty_state(10, 2, 3);
        assert!(s.contains("2 pub"), "got: {s}");
        assert!(s.contains("3 sub"), "got: {s}");
    }
}
