## Context

The graph already provides endpoint identities, message types and normalized QoS profiles. Endpoints on the same topic can have different settings, and a subscriber may still receive data from other publishers.

## Goals / Non-Goals

Explain concrete DDS mismatches for reliability, durability, liveliness, deadline and liveliness lease duration. The finding describes the named endpoints. Overall delivery and the behavior of other middleware require independent evidence.

## Decisions

- For each policy compare the weakest known offer with the strongest known request for the topic's advertised type. Keep one deterministic witness per policy and topic. Work grows linearly with endpoint count.
- Skip unavailable endpoint lists, unresolved policy values and ambiguous topic types. Display finite duration comparisons only when both values are explicit.
- Derive findings from the current snapshot. Preserve the selected topic and finding kind when other findings appear or disappear. The focus view provides the endpoint inventory.

## Risks / Trade-offs

RMW implementations may enforce different QoS policies. The UI specifically identifies the DDS matching rule. One representative pair per policy bounds output on large graphs.
