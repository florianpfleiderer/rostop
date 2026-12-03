## ADDED Requirements

### Requirement: Diagnose concrete requested and offered QoS mismatches

The radar SHALL identify a same-type publisher and subscriber whose known policies conflict under DDS matching rules and show their node names, offered and requested values, and a remediation hint.

#### Scenario: An unmeasured topic has incompatible endpoints

- **WHEN** a publisher offers best effort and a subscriber requests reliable on that topic
- **THEN** the radar shows that pair even when another compatible publisher exists or the topic is unmeasured

#### Scenario: Insufficient evidence

- **WHEN** either endpoint list is unavailable or empty, a policy value is unresolved, or endpoints do not match the advertised type
- **THEN** the radar omits diagnoses dependent on that missing evidence

#### Scenario: Multiple findings and recovery

- **WHEN** endpoint settings change
- **THEN** the radar removes resolved mismatches, retains at most one pair per policy and topic, and preserves selection of a surviving finding
