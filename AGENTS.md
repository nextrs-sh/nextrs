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

## Git workflow

`main` changes only through pull requests, and a pull request merges only
after its required checks pass. A repository ruleset enforces this for
everyone, administrators included. Do not rely on it alone: a maintainer
may merge a pull request or switch the working tree while you work.

- **Never commit to `main` or push to it.** Work on a branch made for the
  task and open a pull request.
- **Check the current branch right before every commit**
  (`git branch --show-current`). If it is not the branch you expect, stop:
  do not commit, and find out what changed first.
- **Check the destination right before every push**, and name the remote
  and the branch explicitly:

  ```bash
  git push origin <branch>
  ```

  Never run a bare `git push`, and never push with a refspec whose
  destination is `main`.
- **Do not merge while required checks are pending or failing**, and do
  not merge at all unless a maintainer asks for that pull request to be
  merged.
- **Use a separate worktree for each concurrent task**
  (`git worktree add -b <branch> ../<dir> origin/main`), rather than
  switching branches in a checkout that someone else is using.
- **Stop at once if the working tree or the branch changes unexpectedly**:
  a different branch, commits you did not make, or files you did not
  touch. Report what you found; do not reset, stash, check out or delete
  anything to get back to the state you expected.

## Changes

- Do not change runtime behaviour, defaults or the CLI's output as part of
  a documentation or repository change; propose it separately.
- Do not weaken, skip or delete tests to make a change pass.
- Do not merge, tag, publish packages or create releases unless a
  maintainer asks for that specific action.
