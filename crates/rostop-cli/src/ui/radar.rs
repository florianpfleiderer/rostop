use ratatui::layout::{Constraint, Layout};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, List, ListItem, ListState, Paragraph, Wrap};
use ratatui::Frame;

use crate::app::App;
use crate::radar::Evidence;

pub(super) fn render(frame: &mut Frame, app: &mut App) {
    app.refresh_radar(app.elapsed_ns());
    let radar = app.radar.as_ref().expect("radar is open");

    let [coverage, list, detail, keys] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(3),
        Constraint::Length(6),
        Constraint::Length(1),
    ])
    .areas(frame.area());
    let status = if let Some(reason) = &app.backend_health {
        format!("Graph unavailable (last known endpoints and types) · {reason}")
    } else if app.paused {
        "Measurement paused · showing graph findings".into()
    } else {
        format!(
            "Measuring {} of {} topics",
            radar.measured,
            app.registry.len()
        )
    };
    frame.render_widget(Paragraph::new(status), coverage);

    let block = Block::default()
        .borders(Borders::ALL)
        .title(" Health Radar ");
    if radar.findings.is_empty() {
        frame.render_widget(
            Paragraph::new("No findings in the available evidence.").block(block),
            list,
        );
    } else {
        let items = radar.findings.iter().map(|finding| {
            let color = match finding.evidence {
                Evidence::TypeConflict(_) | Evidence::Qos(_) => Color::Red,
                Evidence::Silence { .. } => Color::Yellow,
            };
            ListItem::new(Line::from(vec![
                Span::styled(finding.evidence.label(), Style::default().fg(color)),
                Span::raw("  "),
                Span::raw(&finding.topic),
            ]))
        });
        let mut state = ListState::default().with_selected(Some(radar.selected));
        frame.render_stateful_widget(
            List::new(items)
                .block(block)
                .highlight_symbol("> ")
                .highlight_style(Style::default().add_modifier(Modifier::REVERSED)),
            list,
            &mut state,
        );
        let finding = &radar.findings[radar.selected];
        let evidence = match &finding.evidence {
            Evidence::TypeConflict(types) => types.clone(),
            Evidence::Qos(mismatch) => format!(
                "{} offers {} · {} requests {}",
                mismatch.publisher, mismatch.offered, mismatch.subscriber, mismatch.requested
            ),
            Evidence::Silence { quiet_ns } => format!(
                "Last sample {:.1}s ago while measuring.",
                *quiet_ns as f64 / 1e9
            ),
        };
        let lines = vec![Line::from(evidence), Line::from(finding.evidence.hint())];
        frame.render_widget(
            Paragraph::new(lines)
                .block(
                    Block::default()
                        .borders(Borders::ALL)
                        .title(finding.topic.as_str()),
                )
                .wrap(Wrap { trim: false }),
            detail,
        );
    }
    frame.render_widget(
        Paragraph::new("j/k:move  Enter:inspect topic  p:pause  H/Esc:back  q:quit"),
        keys,
    );
}
