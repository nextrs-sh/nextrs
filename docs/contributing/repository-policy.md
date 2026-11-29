# Repository policy

What belongs in this public repository, what does not, and how that is
checked. It applies to every contributor and to automated agents.

## What belongs here

Everything needed to build, test, package, release and evaluate NextRS,
without access to anything private:

- the runtime (`crates/`), the npm packages (`packages/`), examples;
- the test fixtures, test suites and redacted build snapshots;
- build, packaging and release tooling, and the release records
  (`release/`: checksums, licenses, notes, withdrawn builds);
- public documentation (`docs/`, the README files, `CONTRIBUTING.md`,
  `CHANGELOG.md`, `SECURITY.md`);
- the supported benchmark drivers, their methodology, and the **published
  benchmark evidence**: every raw result that a public document, release
  note or code comment cites, unfavourable results included
  ([benchmarks](../../benchmarks/README.md));
- engine and design research that explains the current runtime
  (`experiments/`).

## What does not

These are kept in the maintainers' private engineering repository
(`nextrs-sh/nextrs-labs`), or not kept at all:

| Material | Where it goes |
|---|---|
| Milestone reports, gates, internal reviews, implementation plans | private engineering repository |
| Exploratory and intermediate benchmark campaigns, raw captures no public document cites | private engineering repository |
| Profiling dumps: `perf.data`, folded stacks, heap snapshots, CPU profiles, core dumps | private repository (compressed), or regenerate |
| Maintainer runbooks for publishing and infrastructure | private engineering repository |
| Generated certificates and keys, PID files, caches, build output | nowhere: they are regenerated |
| Environment files, tokens, credentials | nowhere. A secret that was ever pushed must be revoked. |
| Local agent working files (`.claude/`, scratch reports) | nowhere |

The public repository never depends on the private one: no build, test,
installation, benchmark reproduction or contribution step may need it.

**Moving a file out does not make it private.** Everything committed here
stays in the public history, in forks and in caches. Keep internal material
out of commits from the start.

## Benchmark results

`benchmarks/results/` is ignored by git (`.gitignore`) for every file it
does not already track, so local runs, including new runs inside a
published directory, do not end up in commits. Results become public when
a document cites them: cite them from [performance](../performance.md) or
the release notes and add them with `git add -f`. Never select
favourable runs: publish the run the claim is drawn from, with its
environment, and say where NextRS is slower.

## Checks

[`scripts/governance-check.py`](../../scripts/governance-check.py) runs in
CI on every pull request. It fails when a change adds:

- a path that belongs outside the public repository (milestone report
  names, matched case-insensitively and on a best-effort basis, `docs/research/`, `docs/evidence/`, `docs/internal/`,
  `engineering/performance/`, profiling dumps, heap snapshots, `.claude/`,
  `.env` files, private keys, generated certificates, `.npmrc`);
- content that looks like a credential (cloud, GitHub, npm and Slack
  tokens, API keys, private key blocks);
- a file larger than 5 MiB.

Run it before you push:

```bash
python3 scripts/governance-check.py          # changes since origin/main, plus uncommitted files
python3 scripts/governance-check.py --all    # every tracked file
```

A deliberate exception goes in
[`.github/governance-allowlist.txt`](../../.github/governance-allowlist.txt),
one path and a reason per line, and is reviewed like code. An entry skips
every check for that path, the credential patterns included, so keep it to
files whose content is known.

`.gitignore` and the check are guards against accidents, not a security
boundary. Review what a commit contains before pushing it.
