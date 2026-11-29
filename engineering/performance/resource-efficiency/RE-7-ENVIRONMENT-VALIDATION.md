# RE-7A: native Linux infrastructure preflight

Run 2026-11-28 13:3x UTC on the Fedora host, from the tools' sandbox
through `flatpak-spawn --host` (allowed now; it was refused in RE-23B).
Read-only except one throwaway `--rm --network none` container
(`--container-check`). Raw output:
`~/.cache/nextrs-re7/preflight-20261128/preflight-base.txt` and
`preflight-default-context.txt` (copied into
`results/re7/preflight/`).

## 1. What changed since RE-23B

| Item | RE-23B (2026-11-28 morning) | Now |
|---|---|---|
| Host command access | `flatpak-spawn --host` refused | works |
| Native Docker Engine | not seen (only Docker Desktop) | **`docker-ce` 29.9.3 installed, `docker.service` active**, socket `/var/run/docker.sock`, user in group `docker` |
| Current docker context | `desktop-linux` (Docker Desktop VM) | still `desktop-linux` (Docker Desktop **not running**); the native engine is context `default` |
| Podman | — | 6.1.3 installed (not used) |

## 2. Preflight results

**With the user's current context (`desktop-linux`):** 21 FAIL. The
docker checks fail because that context's daemon (Docker Desktop) is not
running; the rest as below.

**With `DOCKER_CONTEXT=default` (this command only; the user's context
was not changed):**

| Check | Result |
|---|---|
| cgroup filesystem | PASS: cgroup2fs; controllers cpuset cpu io memory hugetlb pids rdma misc dmem |
| governor | PASS: `performance` on 6 cores |
| disk | PASS: 713 GiB free |
| docker context | PASS: `default` |
| docker cgroup / driver | PASS: cgroup v2, systemd |
| docker engine | PASS: Fedora Linux 45, engine 29.9.3, 6 CPUs, 15 918 MiB (= host: no VM) |
| container memory enforcement | PASS: a `--memory 256m` container sees `memory.max` 268435456 |
| Node.js | PASS: `/usr/bin/node` 24.18.0 |
| **memory PSI** | **FAIL**: `some avg60` 2.70 → 4.04 (must be 0.00) |
| **load** | **FAIL**: 1-min 3.12 → 4.83 (must be < 0.5 after 5 min idle) |
| **swap** | **FAIL**: 5 773 MiB of zram swap in use |
| campaign images | FAIL (not built): `velasia-*:s1`, `nextrs-s1:*`, `nextrs-fault:*` |
| campaign binaries | FAIL (not built) |

Host state at the time: VS Code, Firefox, GNOME and file indexing
running (the owner's desktop session); 8.3 of 15.9 GiB used, 7.3 GiB
page cache.

## 3. Verdict

- **Engine: acceptable.** The host now has an authoritative environment
  in the brief's sense: native Docker Engine, cgroup v2, systemd driver,
  enforced container memory limits, no VM.
- **Host quiescence: not acceptable.** Memory pressure, load and swap
  fail the preflight; measurements taken now would carry the desktop's
  contention (as RE-5's did: swap was full in every RE-5 series). The
  brief forbids bypassing preflight, and clearing swap or closing the
  desktop session is the owner's action.
- **Images and binaries:** not built. Building them uses the host for
  1.5–2 h; left to the owner's session with the campaign (RE-7-BENCHMARK-PLAN §8),
  because the builds would run on the owner's working desktop and
  are only useful once the host can be quiet.

**RE-7A: BLOCKED (host quiescence; owner action).** No benchmark,
container fault test or soak ran. No cloud VM was provisioned (none
authorized).

## 4. To unblock

1. Use the native engine: `export DOCKER_CONTEXT=default` in the session
   file, or `docker context use default` (changes the user's config).
2. Close the desktop session; run from a text console or SSH.
3. Clear swap (`sudo swapoff /dev/zram0 && sudo swapon /dev/zram0`) or
   disable it for the series, and record it.
4. Wait 5 minutes idle; preflight and `--container-check` must both pass.
5. Then RE-7-BENCHMARK-PLAN §8.

A cloud VM with native containers would be a separate series (not
pooled with this host's), needs paid resources and the owner's
authorization, and was not used.
