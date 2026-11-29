# Contributing to NextRS

Thank you for helping. NextRS is experimental, and some of the most useful
contributions need no Rust at all.

- [Ways to help](#ways-to-help)
- [Before you start](#before-you-start)
- [Development setup](#development-setup)
- [Checks every change must pass](#checks-every-change-must-pass)
- [Compatibility expectations](#compatibility-expectations)
- [Benchmarks](#benchmarks)
- [Pull requests](#pull-requests)
- [What not to commit](#what-not-to-commit)
- [Security issues](#security-issues)
- [License](#license)

## Ways to help

- **Try NextRS on your application** and
  [open an issue](https://github.com/nextrs-sh/nextrs/issues) with what
  worked and what did not. Include the NextRS and Next.js versions, the
  command line, and the output of `nextrs inspect` (and, from 0.1.0-rc.3,
  `nextrs doctor --json`).
- **Report a difference from `next start`,** ideally with a small
  reproduction: the request, and both servers' responses for the same
  build.
- **Improve the documentation** where it confused you.
- **Fix a known gap** from the [compatibility matrix](docs/compatibility.md#known-gaps).

## Before you start

For anything larger than a small fix, open an issue first and describe the
change, so that it can be discussed before you spend time on it. Changes
that alter serving behaviour need a reason grounded in what `next start`
does.

## Development setup

You need Linux x86_64 (glibc 2.35+), Rust 1.98.0 with `rustfmt` and
`clippy`, and Node.js 20.9 or later (CI uses 22.20.0) for `next build`. The
first build downloads a prebuilt V8 library.

```bash
git clone https://github.com/nextrs-sh/nextrs.git
cd nextrs
cargo build --release -p nextrs-cli
(cd fixtures/next-app && npm ci && npx next build)
./target/release/nextrs start fixtures/next-app --port 3001 --js-runtime embedded-v8
```

[Development](docs/contributing/development.md) covers the workspace
layout, the JavaScript workspaces and building from source in detail;
[architecture for contributors](docs/contributing/architecture.md) says
where each part of the code lives.

## Checks every change must pass

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
python3 scripts/governance-check.py
```

CI runs these on every pull request, plus `cargo audit`, the
fixture-dependent tests, and the comparison suites against `next start`
on the pinned Next.js version at 1 and 4 isolates, with the resource
controls off and on. [Testing](docs/contributing/testing.md) explains each
suite and how to run it locally.

Do not weaken a test, skip a suite or lower a threshold to make a change
pass. If a test is wrong, fix it in its own commit and say why.

## Compatibility expectations

- **`next start` is the reference.** A response is compatible only when it
  matches what `next start` returns for the same build. A change to
  serving behaviour should pass the comparison suites
  (`scripts/compat-suite.sh`, `scripts/realworld-suite.sh`), and a new
  behaviour should come with a case in them.
- **Refuse rather than serve wrongly.** A feature NextRS cannot serve
  correctly is reported by `nextrs inspect` and refused at startup, not
  approximated.
- **Intended differences are documented.** Where NextRS deliberately
  differs from `next start` (for example, RFC 9110 answers where
  `next start` returns an error page), the difference is listed in the
  [compatibility reference](docs/compatibility.md).
- **Defaults change only with evidence.** New resource controls start as
  opt-in flags.

## Benchmarks

A change that claims a performance effect should show it with the
[benchmark harnesses](benchmarks/README.md), following the
[methodology](benchmarks/methodology.md): the same build for every
server, interleaved rounds, medians with intervals, and the workloads
where the change does not help. Run benchmarks on an otherwise idle
machine. Raw output stays local unless it becomes published evidence.

## Pull requests

- Keep commits focused, with messages that say what changed and why.
- Describe what you tested, and anything you could not test.
- Update the documentation and [CHANGELOG.md](CHANGELOG.md) for
  user-visible changes.
- `main` changes only through pull requests. A maintainer reviews every
  pull request; CI must be green before it is merged.

## What not to commit

Internal reports, raw benchmark output that no document cites, profiling
dumps, heap snapshots, local agent files, environment files and anything
secret do not belong in this repository. The
[repository policy](docs/contributing/repository-policy.md) lists what
does, and `scripts/governance-check.py` checks every pull request.

## Security issues

Do not open a public issue for a vulnerability. Report it privately, as
[SECURITY.md](SECURITY.md) describes.

## License

NextRS is licensed under either of [MIT](LICENSE-MIT) or
[Apache-2.0](LICENSE-APACHE), at your option. Unless you state otherwise,
any contribution you submit for inclusion is licensed the same way,
without additional terms or conditions.
