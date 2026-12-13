#!/usr/bin/env bash
# Builds the real-world fixtures (applications that use maintained
# libraries in proxy.ts the way their documentation shows) against one
# Next.js version and compares each with `next start`:
#
#   scripts/realworld-suite.sh [--next VERSION] [--isolates N] [--out DIR] [--browser]
#                              [--only auth,intl,platform,...] [--negative-controls]
#                              [--controls identity:both,pass,...]
#
#   auth      fixtures/next-auth-proxy      jose session cookies (tests/compat/auth-proxy.mjs)
#   intl      fixtures/next-intl-proxy      next-intl locale routing (tests/compat/intl-proxy.mjs), and
#                                           builds for its as-needed, pathnames and domains modes
#                                           (tests/compat/intl-variants.mjs)
#   platform  fixtures/next-platform-proxy  a proxy that fetches, external rewrites, instrumentation,
#                                           waitUntil, draft mode, dynamicParams (tests/compat/platform-proxy.mjs)
#   jwks      fixtures/next-jwks-proxy      jose createRemoteJWKSet against a local OpenID provider, ES256/PS256/
#                                           RS256/EdDSA application tokens (tests/compat/jwks-proxy.mjs)
#   authjs    fixtures/next-authjs          Auth.js (next-auth v5): credentials and OpenID Connect sign-in, JWE
#                                           sessions, the authorized callback as proxy (tests/compat/authjs.mjs)
#   otel      fixtures/next-otel            OpenTelemetry with @vercel/otel, exporting to a local collector
#                                           (tests/compat/otel.mjs)
#
# --negative-controls reruns the auth, platform, jwks and authjs suites with
# deliberate defects and expects each run to fail: observation-level ones
# (NEXTRS_NEGATIVE_CONTROL, applied to both servers' observations: only the
# scenarios' own expectations can catch them) and HTTP-level ones
# (tests/compat/negative-proxy.mjs in front of NextRS). A control the suite
# does not catch is reported as MISSED in controls.txt (not a failure of
# the run). The proxy's `pass` mode (no defect) runs first: a suite that
# fails through it is reported as PROXY-BREAKS, and its HTTP-level
# results are not evidence. --controls limits the run to the listed ones.
#
# Without --next each fixture's lockfile is used (npm ci, in place). With
# --next the fixture is copied to a temporary directory and that version is
# installed there. Needs target/release/nextrs, Node.js and npm; --browser
# also runs tests/browser/realworld.mjs (playwright-core, see tests/browser).
# next start listens on 0.0.0.0 (see tests/compat/proxy.mjs). Exits non-zero
# if any suite fails.
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
next_version=""
isolates=1
out=""
browser=0
negative=0
selected=""
only="auth,intl,platform,jwks,authjs,otel"
while [[ $# -gt 0 ]]; do
  case "$1" in
    --next) next_version="$2"; shift 2 ;;
    --isolates) isolates="$2"; shift 2 ;;
    --out) out="$2"; shift 2 ;;
    --browser) browser=1; shift ;;
    --only) only="$2"; shift 2 ;;
    --negative-controls) negative=1; shift ;;
    --controls) negative=1; selected="$2"; shift 2 ;;
    *) echo "unknown argument: $1" >&2; exit 2 ;;
  esac
done

work=""
pids=()
cleanup() {
  for pid in "${pids[@]}"; do kill -- "-$pid" 2>/dev/null || kill "$pid" 2>/dev/null || true; done
  wait 2>/dev/null || true
  if [[ -n "${work:-}" ]]; then rm -rf "$work"; fi
}
trap cleanup EXIT

# NEXTRS_BIN runs the suites against another binary (a release artifact).
nextrs="${NEXTRS_BIN:-$root/target/release/nextrs}"
[[ -x "$nextrs" ]] || { echo "build target/release/nextrs first (or set NEXTRS_BIN)" >&2; exit 2; }
[[ -n "$next_version" ]] && work="$(mktemp -d)"
out="${out:-$(mktemp -d)}"
mkdir -p "$out"
out="$(cd "$out" && pwd)"

# A base whose ports are all free (and none of them a system listener such
# as systemd-resolved's LLMNR on 5355, which accepts but never answers).
port_in_use() { (exec 3<>"/dev/tcp/127.0.0.1/$1") 2>/dev/null; }
for _ in $(seq 1 50); do
  base_port=$((5100 + RANDOM % 600))
  free=1
  for offset in $(seq 0 9); do
    if port_in_use $((base_port + offset)); then free=0; break; fi
  done
  [[ $free == 1 ]] && break
done
next_port=$base_port
nextrs_port=$((base_port + 1))
upstream_port=$((base_port + 2))
closed_port=$((base_port + 3))
# A second upstream that NextRS's network policy does not list (the
# platform fixture's "unlisted" destinations): next start reaches it,
# NextRS must refuse it.
unlisted_port=$((base_port + 4))
# The local OpenID provider (tests/compat/oidc-stub.mjs): its issuer is an
# allowed destination.
oidc_port=$((base_port + 5))
export OIDC_ISSUER="http://127.0.0.1:$oidc_port"
# The OpenTelemetry fixture's collector; spans are exported every 200 ms.
collector_port=$((base_port + 6))
export OTEL_COLLECTOR="http://127.0.0.1:$collector_port" OTEL_BSP_SCHEDULE_DELAY=200
export NEXTRS_UPSTREAM="http://127.0.0.1:$upstream_port"
export NEXTRS_CLOSED_PORT="$closed_port"
export NEXTRS_UNLISTED_PORT="$unlisted_port"
# Test-only secrets, fresh per run and never printed: the auth fixture's
# session key, the platform fixture's draft-mode secret, and the Server
# Action key both servers share.
SESSION_SECRET="$(head -c 32 /dev/urandom | base64 | tr -d '/+=')"
DRAFT_SECRET="$(head -c 18 /dev/urandom | base64 | tr -d '/+=')"
export SESSION_SECRET DRAFT_SECRET
# The JWKS fixture's own signing keys (test keys, fresh per run), and the
# Auth.js fixture's secret and client registration with the provider.
APP_KEYS="$(node "$root/tests/compat/app-keys.mjs")"
AUTH_SECRET="$(head -c 32 /dev/urandom | base64 | tr -d '/+=')"
OIDC_CLIENT_ID="nextrs-test-client"
OIDC_CLIENT_SECRET="$(head -c 18 /dev/urandom | base64 | tr -d '/+=')"
export APP_KEYS AUTH_SECRET OIDC_CLIENT_ID OIDC_CLIENT_SECRET

node "$root/tests/compat/upstream.mjs" --port "$upstream_port" > "$out/upstream.log" 2>&1 &
pids+=($!)
node "$root/tests/compat/upstream.mjs" --port "$unlisted_port" > "$out/upstream-unlisted.log" 2>&1 &
pids+=($!)
node "$root/tests/compat/otel-collector.mjs" --port "$collector_port" > "$out/collector.log" 2>&1 &
pids+=($!)
node "$root/tests/compat/oidc-stub.mjs" --port "$oidc_port" --client-id "$OIDC_CLIENT_ID" --client-secret "$OIDC_CLIENT_SECRET" > "$out/oidc.log" 2>&1 &
pids+=($!)

# prepare FIXTURE -> sets $project (the directory both servers serve).
prepare() {
  local fixture="$1"
  if [[ -z "$next_version" ]]; then
    project="$root/fixtures/$fixture"
    (cd "$project" && npm ci --no-audit --no-fund --loglevel=error)
  else
    project="$work/$fixture"
    mkdir -p "$project"
    (cd "$root/fixtures/$fixture" && git ls-files -z . | xargs -0 -I{} cp --parents {} "$project/")
    (cd "$project" && npm install --no-audit --no-fund --loglevel=error --save-exact "next@$next_version")
  fi
  (cd "$project" && rm -rf .next && NEXT_TELEMETRY_DISABLED=1 npx next build > "$out/build-$fixture.log" 2>&1) || {
    tail -40 "$out/build-$fixture.log"; exit 1;
  }
  echo "$fixture: Next.js $(node -p "require('$project/node_modules/next/package.json').version") built"
}

next_pid=""
nextrs_pid=""
# start FIXTURE [nextrs flags...]
start() {
  local fixture="$1"; shift
  for port in "$next_port" "$nextrs_port"; do
    if curl -s --max-time 2 -o /dev/null "http://127.0.0.1:$port/"; then echo "port $port is still in use" >&2; exit 1; fi
  done
  (cd "$project" && NEXT_TELEMETRY_DISABLED=1 exec setsid npx next start -H 0.0.0.0 -p "$next_port") >> "$out/next-start-$fixture.log" 2>&1 &
  next_pid=$!
  pids+=($next_pid)
  "$nextrs" start "${serve_dir:-$project}" --port "$nextrs_port" --pass-forwarded-headers --js-runtime embedded-v8 --isolates "$isolates" \
    --js-stall-timeout 3 --request-timeout 15 \
    --js-env NEXTRS_UPSTREAM --js-env NEXTRS_CLOSED_PORT --js-env NEXTRS_UNLISTED_PORT \
    --js-env SESSION_SECRET --js-env DRAFT_SECRET --js-env OIDC_ISSUER --js-env APP_KEYS \
    --js-env AUTH_SECRET --js-env OIDC_CLIENT_ID --js-env OIDC_CLIENT_SECRET \
    --js-env OTEL_COLLECTOR --js-env OTEL_BSP_SCHEDULE_DELAY --net-allow "$OTEL_COLLECTOR" \
    --net-allow "http://127.0.0.1:$upstream_port" --net-allow "http://127.0.0.1:$closed_port" \
    --net-allow "$OIDC_ISSUER" --net-allow-addr 127.0.0.1 "$@" >> "$out/nextrs-$fixture.log" 2>&1 &
  nextrs_pid=$!
  pids+=($nextrs_pid)
  for port in "$next_port" "$nextrs_port"; do
    for _ in $(seq 1 120); do
      curl -s --max-time 2 -o /dev/null "http://127.0.0.1:$port/api/health" && break
      sleep 0.25
    done
    curl -s --max-time 2 -o /dev/null "http://127.0.0.1:$port/api/health" || { echo "server on $port did not start" >&2; tail -20 "$out"/*-"$fixture".log; exit 1; }
  done
}
stop() {
  kill -TERM -- "-$next_pid" 2>/dev/null || kill -TERM "$next_pid" 2>/dev/null || true
  kill -TERM "$nextrs_pid" 2>/dev/null || true
  for port in "$next_port" "$nextrs_port"; do
    for _ in $(seq 1 80); do
      curl -s --max-time 2 -o /dev/null "http://127.0.0.1:$port/" || break
      sleep 0.25
    done
  done
  if curl -s --max-time 2 -o /dev/null "http://127.0.0.1:$next_port/" || curl -s --max-time 2 -o /dev/null "http://127.0.0.1:$nextrs_port/"; then
    kill -KILL -- "-$next_pid" 2>/dev/null || true
    kill -KILL "$nextrs_pid" 2>/dev/null || true
    sleep 1
  fi
  for port in "$next_port" "$nextrs_port"; do
    if curl -s --max-time 2 -o /dev/null "http://127.0.0.1:$port/"; then echo "a server on port $port did not stop" >&2; exit 1; fi
  done
  wait "$next_pid" "$nextrs_pid" 2>/dev/null || true
}

baseline="http://127.0.0.1:$next_port"
candidate="http://127.0.0.1:$nextrs_port"
status=0
run() {
  local name="$1"; shift
  if node "$@" > "$out/$name.txt" 2>&1; then
    echo "PASS  $name ($(tail -1 "$out/$name.txt"))"
  else
    echo "FAIL  $name"; tail -25 "$out/$name.txt"; status=1
  fi
}
cd "$root"
wants() { [[ ",$only," == *",$1,"* ]]; }

# controls NAME SUITE-FUNCTION: SUITE-FUNCTION CANDIDATE-URL runs the suite.
control_port=$((base_port + 7))
controls() {
  local name="$1" suite="$2"
  [[ $negative == 1 ]] || return 0
  chosen() { [[ -z "$selected" || ",$selected," == *",$1,"* ]]; }
  for control in identity:both allow:both set-cookie:both location:both ledger-twice:both ledger-lost:both; do
    chosen "$control" || continue
    if NEXTRS_NEGATIVE_CONTROL="$control" "$suite" "$candidate" > "$out/control-$name-${control%%:*}.txt" 2>&1; then
      echo "MISSED control $control ($name)" | tee -a "$out/controls.txt"
    else
      echo "CAUGHT control $control ($name): $(tail -1 "$out/control-$name-${control%%:*}.txt")" | tee -a "$out/controls.txt"
    fi
  done
  for mode in pass replay-post drop-action strip-credentials swap-identity strip-set-cookie wrong-location; do
    chosen "$mode" || continue
    node "$root/tests/compat/negative-proxy.mjs" --listen "$control_port" --target "$candidate" --mode "$mode" > "$out/negative-proxy-$name-$mode.log" 2>&1 &
    local proxy=$!
    for _ in $(seq 1 40); do port_in_use "$control_port" && break; sleep 0.1; done
    if "$suite" "http://127.0.0.1:$control_port" > "$out/control-$name-$mode.txt" 2>&1; then
      if [[ $mode == pass ]]; then echo "PROXY-OK ($name)" | tee -a "$out/controls.txt"
      else echo "MISSED control $mode ($name)" | tee -a "$out/controls.txt"; fi
    elif [[ $mode == pass ]]; then
      echo "PROXY-BREAKS ($name): $(tail -1 "$out/control-$name-$mode.txt")" | tee -a "$out/controls.txt"
    else
      echo "CAUGHT control $mode ($name): $(tail -1 "$out/control-$name-$mode.txt")" | tee -a "$out/controls.txt"
    fi
    kill -TERM "$proxy" 2>/dev/null || true
    wait "$proxy" 2>/dev/null || true
  done
}

if wants auth; then
  prepare next-auth-proxy
  start next-auth-proxy
  run auth-proxy tests/compat/auth-proxy.mjs --baseline "$baseline" --candidate "$candidate" --upstream "$NEXTRS_UPSTREAM" \
    --dist "$project/.next" --json "$out/auth-proxy.json"
  suite_auth() { node tests/compat/auth-proxy.mjs --baseline "$baseline" --candidate "$1" --upstream "$NEXTRS_UPSTREAM" --dist "$project/.next"; }
  controls auth suite_auth
  if [[ $browser == 1 ]]; then
    run browser-auth tests/browser/realworld.mjs --app auth --baseline "$baseline" --candidate "$candidate" \
      --upstream "$NEXTRS_UPSTREAM" --json "$out/browser-auth.json"
  fi
  stop
fi

if wants intl && [[ -d "$root/fixtures/next-intl-proxy" ]]; then
  prepare next-intl-proxy
  start next-intl-proxy
  run intl-proxy tests/compat/intl-proxy.mjs --baseline "$baseline" --candidate "$candidate" --upstream "$NEXTRS_UPSTREAM" \
    --dist "$project/.next" --json "$out/intl-proxy.json"
  if [[ $browser == 1 ]]; then
    run browser-intl tests/browser/realworld.mjs --app intl --baseline "$baseline" --candidate "$candidate" \
      --upstream "$NEXTRS_UPSTREAM" --json "$out/browser-intl.json"
  fi
  stop
  # next-intl's other routing modes: one build each (own distDir; next
  # start reads it from next.config with the same NEXTRS_VARIANT).
  for variant in as-needed pathnames domains; do
    (cd "$project" && rm -rf ".next-$variant" && NEXTRS_VARIANT="$variant" NEXT_TELEMETRY_DISABLED=1 npx next build > "$out/build-intl-$variant.log" 2>&1) || {
      tail -40 "$out/build-intl-$variant.log"; exit 1;
    }
    NEXTRS_VARIANT="$variant" serve_dir="$project/.next-$variant" start next-intl-proxy
    run "intl-$variant" tests/compat/intl-variants.mjs --variant "$variant" --baseline "$baseline" --candidate "$candidate" \
      --json "$out/intl-$variant.json"
    stop
  done
fi

if wants platform && [[ -d "$root/fixtures/next-platform-proxy" ]]; then
  prepare next-platform-proxy
  # External rewrites and the proxy's fetches reach the upstream and the
  # closed port only: they are the allowed destinations (127.0.0.1 the one
  # allowed non-public address); the unlisted upstream is refused.
  start next-platform-proxy
  run platform-proxy tests/compat/platform-proxy.mjs --baseline "$baseline" --candidate "$candidate" --upstream "$NEXTRS_UPSTREAM" \
    --dist "$project/.next" --isolates "$isolates" --json "$out/platform-proxy.json"
  suite_platform() { node tests/compat/platform-proxy.mjs --baseline "$baseline" --candidate "$1" --upstream "$NEXTRS_UPSTREAM" --dist "$project/.next" --isolates "$isolates"; }
  controls platform suite_platform
  stop
fi

if wants jwks && [[ -d "$root/fixtures/next-jwks-proxy" ]]; then
  prepare next-jwks-proxy
  start next-jwks-proxy
  run jwks-proxy tests/compat/jwks-proxy.mjs --baseline "$baseline" --candidate "$candidate" --oidc "$OIDC_ISSUER" \
    --upstream "$NEXTRS_UPSTREAM" --dist "$project/.next" --isolates "$isolates" --json "$out/jwks-proxy.json"
  suite_jwks() { node tests/compat/jwks-proxy.mjs --baseline "$baseline" --candidate "$1" --oidc "$OIDC_ISSUER" --upstream "$NEXTRS_UPSTREAM" --dist "$project/.next" --isolates "$isolates"; }
  controls jwks suite_jwks
  stop
fi

if wants authjs && [[ -d "$root/fixtures/next-authjs" ]]; then
  prepare next-authjs
  start next-authjs
  run authjs tests/compat/authjs.mjs --baseline "$baseline" --candidate "$candidate" --oidc "$OIDC_ISSUER" \
    --upstream "$NEXTRS_UPSTREAM" --project "$project" --isolates "$isolates" --json "$out/authjs.json"
  suite_authjs() { node tests/compat/authjs.mjs --baseline "$baseline" --candidate "$1" --oidc "$OIDC_ISSUER" --upstream "$NEXTRS_UPSTREAM" --project "$project" --isolates "$isolates"; }
  controls authjs suite_authjs
  stop
fi

if wants otel && [[ -d "$root/fixtures/next-otel" ]]; then
  prepare next-otel
  start next-otel
  run otel tests/compat/otel.mjs --baseline "$baseline" --candidate "$candidate" --collector "$OTEL_COLLECTOR" \
    --isolates "$isolates" --json "$out/otel.json"
  stop
fi

echo "{\"isolates\":$isolates,\"status\":$status}" > "$out/summary.json"
exit $status
