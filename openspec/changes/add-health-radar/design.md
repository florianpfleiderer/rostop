## Context

Live subscriptions measure the selected topic by default. Discovery can report several distinct advertised types even for an unmeasured topic.

## Goals / Non-Goals

This slice supports two findings, a compact terminal view, topic drill-down and an offline demonstration. Pinboard, snapshot diff and additional radar signals are separate increments.

## Decisions

- Carry a type conflict explicitly from discovery. Rank conflicts first, then silence, with topic names breaking ties.
- Retain the three latest monotonic arrivals per topic across poll batches. A warning requires a quiet interval of at least five seconds and five times the larger of the last two inter-arrival gaps. Reset evidence across observation interruptions.
- Opening and browsing the radar preserves subscription interest. Enter opens the selected finding's topic in the existing focus view.
- Derive findings from the current graph with bounded per-topic state and expose measurement coverage in the radar.

## Risks / Trade-offs

Event-driven topics can naturally stop after a burst. The warning describes observed silence and gives a publisher check. The threshold is a heuristic. Demo fixtures and regression tests distinguish silence from missing evidence.
