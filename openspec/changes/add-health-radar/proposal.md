## Why

Operators currently inspect topics individually to find a stalled stream or diagnose competing message types. The live backend already distinguishes discovery from measurement and timestamps raw samples on arrival.

## What Changes

- Add a ranked Health Radar for conflicting advertised types and previously active streams that have gone quiet.
- Show the evidence and a next diagnostic step, with direct navigation to the topic.
- Include repeatable demo anomalies and an explicitly unmeasured topic.

## Capabilities

### New Capabilities

- `health-radar` provides passive diagnosis from the current graph and observed sample arrivals.

### Modified Capabilities

## Impact

The CLI consumes graph and measurement events from the existing backends. rostop-core retains bounded timing evidence. This delivers the first Health Radar slice of issue #38.
