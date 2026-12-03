## Why

A topic can have traffic while one subscriber cannot match a publisher's offered QoS. The radar can explain this directly from endpoint discovery, including for topics outside the current measurement selection.

## What Changes

- Surface concrete DDS requested/offered policy mismatches in Health Radar, with publisher and subscriber names, policy values and a remediation hint.
- Provide a repeatable, visible QoS mismatch in demo mode.

## Capabilities

### New Capabilities

- `endpoint-qos-diagnosis` evaluates endpoint QoS evidence for the radar.

### Modified Capabilities

## Impact

Uses the existing endpoint snapshots, radar and topic focus view. The workflow adds no subscriptions.
