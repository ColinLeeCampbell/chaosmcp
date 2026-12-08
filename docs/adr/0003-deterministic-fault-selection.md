# ADR 0003: Stable, per-rule seeded randomness

**Status:** accepted (2026-12-08)

General-purpose RNG crates do not promise stable output streams across
versions. A dependency upgrade could silently change which requests a recorded
scenario faults.

**Decision:**

- Use SplitMix64. It is about ten lines, its output for a given seed is fixed by
  definition, and a known-answer test checks it.
- Give each rule its own stream, derived from `(spec.seed, rule declaration
  index)`. A rule draws whenever its selector and occurrence conditions hold,
  whether or not a higher-priority rule wins.
- At most one fault applies per request: the first candidate in (priority,
  declaration) order.

**Consequences.** Decisions depend only on the scenario, the seed and the
ordered request sequence, and editing one rule cannot perturb another rule's
draws. Concurrent clients still have a nondeterministic arrival order, and the
documentation says so plainly.
