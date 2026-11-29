#!/usr/bin/env python3
"""Repository governance check: internal artifacts, secrets, large files.

Checks the files a change adds or modifies (default), or every tracked file
(--all), against the public repository policy in
docs/contributing/repository-policy.md:

  1. paths that belong outside the public repository (internal milestone
     reports, local research and evidence trees, profiling dumps, heap
     snapshots, local agent files, environment files, private keys);
  2. credentials in file contents (cloud, GitHub, npm and Slack tokens,
     API keys, private key blocks);
  3. files larger than --max-mib (default 5 MiB).

A finding can be accepted for one path by listing the path, a tab and the
reason in .github/governance-allowlist.txt. The check is a guard against
accidents, not a security boundary: it sees only what is committed, and a
secret that was ever pushed must be revoked, not just deleted.

  python3 scripts/governance-check.py                 # changes since origin/main
  python3 scripts/governance-check.py --base REF      # changes since REF's merge base
                                                      # (every commit's content, not only the result)
  python3 scripts/governance-check.py --all           # every tracked file
  python3 scripts/governance-check.py --dir PATH --secrets-only
                                                      # any directory, no git (archives)

Exit status: 0 no findings, 1 findings, 2 usage or git error.
"""

import argparse
import fnmatch
import os
import re
import subprocess
import sys

# Paths that must not be committed to the public repository. Patterns are
# matched against the repository-relative path with fnmatch (`*` also
# matches `/`).
PROHIBITED_PATHS = [
    ("engineering/performance/*", "internal performance investigation reports belong in the private engineering repository"),
    ("docs/research/*", "local research notes belong in the private engineering repository"),
    ("docs/evidence/*", "local evidence and raw captures belong in the private engineering repository"),
    ("docs/internal/*", "internal documents belong in the private engineering repository"),
    ("internal/*", "internal documents belong in the private engineering repository"),
    ("RG-[0-9]*/*", "milestone working reports belong in the private engineering repository"),
    ("release/PUBLISHING.md", "the maintainer publishing runbook is internal"),
    ("*.heapsnapshot", "V8 heap snapshot"),
    ("*.heapprofile", "heap profile"),
    ("*.heaptimeline", "heap timeline"),
    ("*.cpuprofile", "CPU profile"),
    ("*.folded", "folded profiling stacks"),
    ("*perf.data", "perf recording"),
    ("*perf.data.old", "perf recording"),
    ("*.perf.data", "perf recording"),
    ("*.trace.json", "trace capture"),
    ("*/core.[0-9]*", "core dump"),
    ("core.[0-9]*", "core dump"),
    ("*.dmp", "crash dump"),
    ("*.pid", "process ID file"),
    (".claude/*", "local agent working files"),
    ("*/.claude/*", "local agent working files"),
    ("*.env", "environment file"),
    ("*/.env", "environment file"),
    (".env", "environment file"),
    ("*/.env.*", "environment file"),
    (".env.*", "environment file"),
    ("*.key", "private key file"),
    ("*.p12", "key store"),
    ("*.pfx", "key store"),
    ("*.jks", "key store"),
    ("*/certs/*", "generated certificates"),
    ("*.npmrc", "npm configuration (may hold a token)"),
]

# Exceptions to PROHIBITED_PATHS that are always allowed.
ALLOWED_PATHS = [
    "*.env.example",
    "*/.env.example",
]

SECRET_PATTERNS = [
    ("AWS access key ID", re.compile(rb"\b(AKIA|ASIA)[0-9A-Z]{16}\b")),
    ("GitHub token", re.compile(rb"\bgh[pousr]_[A-Za-z0-9]{36,}\b")),
    ("GitHub fine-grained token", re.compile(rb"\bgithub_pat_[A-Za-z0-9_]{60,}\b")),
    ("npm token", re.compile(rb"\bnpm_[A-Za-z0-9]{36}\b")),
    ("Slack token", re.compile(rb"\bxox[abposr]-[A-Za-z0-9-]{10,}\b")),
    ("Slack webhook", re.compile(rb"hooks\.slack\.com/services/T[A-Za-z0-9_/]+")),
    ("Google API key", re.compile(rb"\bAIza[0-9A-Za-z_-]{35}\b")),
    ("Stripe live key", re.compile(rb"\b[rs]k_live_[0-9A-Za-z]{20,}\b")),
    ("API secret key", re.compile(rb"\bsk-(ant-|proj-)?[A-Za-z0-9_-]{32,}\b")),
    ("private key block", re.compile(rb"-----BEGIN ((RSA|EC|DSA|OPENSSH|ENCRYPTED) )?PRIVATE KEY-----")),
    ("npm auth token in config", re.compile(rb"_authToken\s*=\s*[^\s$]{16,}")),
    ("Railway or Vercel token", re.compile(rb"\b(RAILWAY|VERCEL)_(API_)?TOKEN\s*[=:]\s*['\"]?[A-Za-z0-9-]{20,}")),
]

TEXT_SCAN_LIMIT = 8 * 1024 * 1024


def git(*args, cwd=None):
    out = subprocess.run(["git", *args], cwd=cwd, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    if out.returncode != 0:
        sys.stderr.write(out.stderr.decode(errors="replace"))
        sys.exit(2)
    return out.stdout


def load_allowlist(root):
    allow = {}
    path = os.path.join(root, ".github", "governance-allowlist.txt")
    if os.path.exists(path):
        with open(path, encoding="utf-8") as f:
            for line in f:
                line = line.rstrip("\n")
                if not line or line.startswith("#"):
                    continue
                entry, _, reason = line.partition("\t")
                if not reason.strip():
                    sys.stderr.write(f"governance-allowlist.txt: {entry}: a reason is required\n")
                    sys.exit(2)
                allow[entry.strip()] = reason.strip()
    return allow


def allowed(path, allow):
    return any(fnmatch.fnmatchcase(path, p) for p in list(allow) + ALLOWED_PATHS)


# Milestone report names are matched on the file name, case-insensitively:
# best effort, not a guarantee.
REPORT_NAMES = [
    ("phase-[0-9]*.md", "milestone reports belong in the private engineering repository"),
    ("pr-phase-*.md", "pull request drafts belong in the private engineering repository"),
    ("re-[0-9]*-*.md", "milestone reports belong in the private engineering repository"),
    ("rg-[0-9]*.md", "milestone reports belong in the private engineering repository"),
]


def check_path(path):
    for pattern, why in PROHIBITED_PATHS:
        if fnmatch.fnmatchcase(path, pattern):
            return why
    name = os.path.basename(path).lower()
    for pattern, why in REPORT_NAMES:
        if fnmatch.fnmatchcase(name, pattern):
            return why
    return None


def check_secrets(full):
    try:
        with open(full, "rb") as f:
            data = f.read(TEXT_SCAN_LIMIT)
    except OSError:
        return []
    return check_secret_bytes(data)


def check_secret_bytes(data):
    data = data[:TEXT_SCAN_LIMIT]
    if b"\0" in data[:8192]:
        return []
    found = []
    for name, rx in SECRET_PATTERNS:
        m = rx.search(data)
        if m:
            line = data.count(b"\n", 0, m.start()) + 1
            found.append(f"{name} (line {line})")
    return found


def history_blobs(root, mb):
    """Every blob a non-merge commit in mb..HEAD added or modified, with its
    path and commit: a file added in one commit and removed in a later one
    is gone from the final diff but stays in history after the merge."""
    out = git("log", "--no-merges", "--no-renames", "--format=%x00%h", "--raw", "--no-abbrev",
              "-z", "--diff-filter=AM", f"{mb}..HEAD", cwd=root).decode("utf-8", "surrogateescape")
    blobs, commit = [], None
    fields = out.split("\0")
    i = 0
    while i < len(fields):
        f = fields[i]
        if f.startswith("\n"):
            f = f[1:]
        if f and not f.startswith(":") and 7 <= len(f) <= 64 and all(c in "0123456789abcdef" for c in f):
            commit = f[:9]
        elif f.startswith(":"):
            meta = f.split()
            if len(meta) >= 5 and i + 1 < len(fields):
                blobs.append((fields[i + 1], meta[3], commit))
                i += 1
        i += 1
    return blobs


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("--base", default=None, help="compare against the merge base with REF (default origin/main)")
    ap.add_argument("--all", action="store_true", help="check every tracked file")
    ap.add_argument("--dir", default=None, help="check every file under DIR without git")
    ap.add_argument("--secrets-only", action="store_true", help="only scan contents for credentials")
    ap.add_argument("--max-mib", type=float, default=5.0, help="largest allowed file (MiB)")
    a = ap.parse_args()

    if a.dir:
        root = os.path.abspath(a.dir)
        files = []
        for d, dirs, names in os.walk(root):
            dirs[:] = [x for x in dirs if x != ".git"]
            for n in names:
                files.append(os.path.relpath(os.path.join(d, n), root))
        allow = {}
    else:
        root = git("rev-parse", "--show-toplevel").decode().strip()
        allow = load_allowlist(root)
        if a.all:
            files = git("ls-files", "-z", cwd=root).decode().split("\0")
        else:
            base = a.base or "origin/main"
            mb = git("merge-base", base, "HEAD", cwd=root).decode().strip()
            files = git("diff", "--name-only", "-z", "--diff-filter=ACMR", mb, cwd=root).decode().split("\0")
            # Uncommitted and untracked files are checked too when run locally.
            files += git("diff", "--name-only", "-z", "--diff-filter=ACMR", cwd=root).decode().split("\0")
            files += git("ls-files", "-z", "--others", "--exclude-standard", cwd=root).decode().split("\0")
        files = sorted({f for f in files if f})

    findings = []
    if not a.dir and not a.all:
        # Intermediate content of the change's commits, not only its result.
        head = {}
        for line in git("ls-tree", "-r", "-z", "HEAD", cwd=root).decode("utf-8", "surrogateescape").split("\0"):
            if line:
                meta, path = line.split("\t", 1)
                head[path] = meta.split()[2]
        seen = set()
        for path, blob, commit in history_blobs(root, mb):
            if head.get(path) == blob or (path, blob) in seen or allowed(path, allow):
                continue
            seen.add((path, blob))
            where = f"{path} (in commit {commit})"
            if not a.secrets_only:
                why = check_path(path)
                if why:
                    findings.append((where, f"prohibited path: {why}"))
                size = int(git("cat-file", "-s", blob, cwd=root).decode().strip())
                if size > a.max_mib * 1024 * 1024:
                    findings.append((where, f"large file: {size / 1048576:.1f} MiB > {a.max_mib:g} MiB"))
            for s_ in check_secret_bytes(git("cat-file", "blob", blob, cwd=root)):
                findings.append((where, f"possible credential: {s_}"))
    for path in files:
        full = os.path.join(root, path)
        if not os.path.isfile(full) or os.path.islink(full):
            continue
        if allowed(path, allow):
            continue
        if not a.secrets_only:
            why = check_path(path)
            if why:
                findings.append((path, f"prohibited path: {why}"))
            size = os.path.getsize(full)
            if size > a.max_mib * 1024 * 1024:
                findings.append((path, f"large file: {size / 1048576:.1f} MiB > {a.max_mib:g} MiB"))
        for s in check_secrets(full):
            findings.append((path, f"possible credential: {s}"))

    for path, msg in findings:
        print(f"{path}: {msg}")
    scope = "directory" if a.dir else ("tracked files" if a.all else "changed files")
    print(f"governance check: {len(files)} {scope}, {len(findings)} finding(s)", file=sys.stderr)
    if findings:
        print("See docs/contributing/repository-policy.md. Accept a deliberate exception in "
              ".github/governance-allowlist.txt (path<TAB>reason).", file=sys.stderr)
    return 1 if findings else 0


if __name__ == "__main__":
    sys.exit(main())
