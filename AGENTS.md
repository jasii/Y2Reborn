# Y2Reborn working rules

Write code to [the coding standard](https://github.com/SchulzCode/Y2Linux/blob/main/docs/CODING-STANDARD.md)
(Y2Linux `docs/CODING-STANDARD.md`; it covers Reborn and the platform alike).

## Before committing

Review the complete change, including staged and new files, and run `git diff --check HEAD`.
Choose the smallest applicable check below. CI still runs the full suite.

- **Docs only** — verify the edited content and links. For developer tooling only, exercise the
  changed tool, including its failure paths. No firmware builds or platform tests are needed.
- **Isolated test-only changes** — run the affected tests and crate formatting and Clippy, e.g.
  `python3 tools/dev/check.py reborn-platform --test-only sleep_owner_tests`. If shared fixtures
  change, the affected tests are unclear, or the filter misses tests, run the whole crate.
- **Routine implementation changes** — pass all affected packages, including affected consumers,
  e.g. `python3 tools/dev/check.py reborn-platform reborn`. This checks formatting, strict
  all-target Clippy and the full test suite for those packages.
- **Shared interfaces and releases** — run `python3 tools/dev/check.py --full` for public API,
  cross-crate protocol, platform contract, persisted format, workspace dependency, build system,
  or release changes, and whenever impact is uncertain. This runs workspace formatting, strict
  all-target Clippy, workspace tests and Y2Linux's `tools/development/platform-gate.sh`.

Use Linux or WSL with a warm Cargo target directory. Check the exact sources being committed.
Reuse passing results for unchanged inputs within a task. Never narrow a failed check to pass it.

## Repository rules

Records from the platform are read in their `y2p-contract` types; the contract crate is edited in Y2Linux only and
copied here with `release.py sync-contract`.

Preserve the existing configured Git author/committer identity. Do not modify identity settings or add model
attribution.

Use a single-branch workflow on `main` in both `Y2Reborn` and `Y2Linux`: all work, upstream merges, and releases
land directly on `main`. Do not leave unmerged feature branches or extra worktrees.
