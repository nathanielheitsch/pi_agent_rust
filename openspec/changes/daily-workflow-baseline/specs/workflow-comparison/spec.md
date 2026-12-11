# Daily workflow comparison

## Purpose

Define when a local comparison between Rust Pi and the owner's TypeScript Pi provides usable evidence about interactive speed and resource use.

## ADDED Requirements

### Requirement: Compare equivalent completed work

The runner SHALL exercise both implementations in the same invocation on equivalent fresh workspace and session fixtures, using the same replayed task with no network dependency.

#### Scenario: Both clients complete the edit and resume

- **WHEN** each client accepts input, reads the file, makes two chained anchored edits and resumes its session
- **THEN** the runner verifies the expected final bytes and the restored edit history for each client before reporting comparative results.

#### Scenario: The workflows diverge

- **WHEN** an edit fails, the second edit requires an extra read, the session cannot resume, or either client's output differs from the fixture
- **THEN** the runner records the failing arm and step and does not report that run as a performance win.

### Requirement: Report reproducible comparative measurements

The report SHALL identify both builds and configurations, the host and fixture, the reproduction command, the process scope and sampling method. It SHALL preserve raw samples, units and limitations for prompt readiness, idle and peak RSS, and CPU time.

#### Scenario: Rust loses on a metric

- **WHEN** both arms finish equivalent work and Rust uses more memory or takes longer
- **THEN** the report includes that result alongside improvements, without changing the workload or excluding slow samples.

#### Scenario: Evidence is incomplete

- **WHEN** an arm or a required measurement is missing
- **THEN** the report identifies the missing evidence and withholds the unsupported comparison rather than treating the missing value as zero.
