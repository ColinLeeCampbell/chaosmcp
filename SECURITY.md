# Security policy

## Intended use

ChaosMCP deliberately breaks things. Use it only in development and test
environments you are authorized to test. It is not designed to run against
production systems.

Built-in safeguards:

- No faults are injected unless a scenario is supplied.
- The upstream is an explicit command, executed without a shell. No arguments
  are interpolated.
- `process_exit` affects only the proxy's own child process.
- The proxy never retries requests, so it never adds side effects of its own.
- Experiments are bounded by `max_faults`, `max_duration_ms`, message size and
  pending-request limits.
- Event logs exclude payloads, environment variables and upstream arguments by
  default. `--capture-payloads` redacts sensitive-looking keys, but it cannot
  find secrets embedded in free text.

Treat scenario files, event logs and fixture state as test artifacts. Do not
point `--capture-payloads` at real credentials or personal data.

## Reporting a vulnerability

Please report vulnerabilities privately through GitHub's "Report a
vulnerability" (Security Advisories) on this repository, not in public issues.
Include reproduction steps and affected versions. We aim to acknowledge
reports within 5 business days.
