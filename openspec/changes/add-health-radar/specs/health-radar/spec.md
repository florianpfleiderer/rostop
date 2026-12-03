## ADDED Requirements

### Requirement: Rank observable topic problems

The radar SHALL rank competing advertised types ahead of silence, show severity, evidence and a diagnostic hint, and order equal-severity findings by topic name.

#### Scenario: Discovery reports competing types

- **WHEN** a topic advertises multiple distinct message types
- **THEN** the radar identifies the topic and the conflicting types even when traffic measurement is unavailable

#### Scenario: A measured stream stops

- **WHEN** a continuously measured stream with a recent cadence goes quiet beyond the silence threshold
- **THEN** the radar reports the elapsed time since the last arrival and clears the warning when traffic resumes

#### Scenario: Missing evidence

- **WHEN** measurement is unavailable, paused or has insufficient arrivals since an interruption
- **THEN** the radar suppresses silence findings for the affected topics

### Requirement: Inspect findings in the terminal

The radar SHALL provide keyboard navigation, measurement coverage and access to the underlying topic in an 80-column terminal.

#### Scenario: Inspect a ranked finding

- **WHEN** an operator selects a finding and presses Enter
- **THEN** the existing focus view opens for that topic

#### Scenario: Browse findings

- **WHEN** an operator browses the radar or returns to the table
- **THEN** browsing preserves the underlying topic selection and observation policy
