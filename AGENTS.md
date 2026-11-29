# Instructions for automated agents

These rules apply to any coding agent working in this repository, in
addition to [CONTRIBUTING.md](CONTRIBUTING.md).

## Public and private material

This is a public repository. Follow the
[repository policy](docs/contributing/repository-policy.md):

- **Do not write internal reports into this repository.** Milestone
  reports, gates, reviews, implementation plans, investigation notes and
  working logs belong in the maintainers' private engineering repository
  or in a directory outside this checkout, never under `docs/`,
  `engineering/` or `benchmarks/`.
- **Keep raw benchmark output local.** New output under
  `benchmarks/results/` is ignored by git. Commit a result only when a
  public document cites it, following
  [Adding a result](benchmarks/README.md#adding-a-result).
- **No profiling dumps, heap snapshots, core dumps, generated keys or
  certificates, environment files or credentials** in commits.
- **Public documentation is written for users and contributors.** Name
  datasets and builds by date and commit, not by internal milestone
  identifiers, and claim only what published evidence supports.
- **The public repository must not depend on private material:** no
  build, test, benchmark or documentation step may need it.

Before committing, run:

```bash
python3 scripts/governance-check.py
```

`.gitignore` and the check are guards against accidents, not a security
boundary: review `git status` and the staged diff yourself.

## Changes

- Do not change runtime behaviour, defaults or the CLI's output as part of
  a documentation or repository change; propose it separately.
- Do not weaken, skip or delete tests to make a change pass.
- Do not merge, tag, publish packages or create releases unless a
  maintainer asks for that specific action.
