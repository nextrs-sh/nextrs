#!/usr/bin/env bash
# Builds the compatibility fixture against one Next.js version and runs every
# HTTP-level comparison against `next start`:
#
#   scripts/compat-suite.sh [--next VERSION] [--isolates N] [--out DIR] [--browser]
#                           [--cache-components] [--intercept] [--proxy] [--proxy-combinations]
#                           [--images] [--only-images] [--pages] [--only-pages]
#                           [--only-i18n] [--og] [--only-og] [--adapter] [--deployment-id ID]
#
# Without --next the fixture's pinned lockfile is used (npm ci, in place).
# With --next the fixture is copied to a temporary directory and that
# version is installed there, so the pinned baseline is never modified.
#
# NextRS runs with --pass-forwarded-headers in every comparison: next start
# passes X-Forwarded-* through from every client, and several suites send
# them. NextRS's own default (removed unless --trusted-proxy) is tested in
# crates/nextrs-server/tests/proxy.rs.
#
# Needs target/release/nextrs (cargo build --release -p nextrs-cli), Node.js
# and npm. --browser also runs the browser-driven Server Action suite
# (tests/browser: npm ci there, and a Chromium for playwright-core).
# --cache-components also builds fixtures/next-cache-components (Cache
# Components on) and runs tests/compat/cache-components.mjs,
# tests/compat/cache-private.mjs and tests/compat/cache-intercept.mjs
# (interception routes in a Cache Components build) against it, then
# fixtures/next-cache-handlers (custom cacheHandlers and cacheHandler)
# three times (default, no-memory, legacy-only) with
# tests/compat/cache-handlers.mjs; the default build also across an
# isolate replacement.
# --intercept also builds fixtures/next-intercept (interception routes) twice
# (default, and base-path: basePath "/base") and runs
# tests/compat/intercept.mjs on each (with --browser,
# tests/browser/intercept.mjs too).
# --proxy also builds fixtures/next-proxy (proxy.ts and next.config
# headers/redirects/rewrites) three times (default, basePath, trailingSlash)
# and runs tests/compat/proxy.mjs and tests/compat/routing-config.mjs on
# each (with --browser, tests/browser/proxy.mjs too). next start serves it
# on 0.0.0.0: bound to 127.0.0.1 it proxies its own proxy rewrites over
# HTTP (see tests/compat/proxy.mjs).
# --proxy-combinations (with --proxy) adds three builds of the same fixture:
# basePath with trailingSlash, a path assetPrefix and
# experimental.caseSensitiveRoutes (proxy, routing-config, and for the last
# two tests/compat/config-flags.mjs).
# --images builds fixtures/next-image four times (default; alt: basePath, SVG
# allowed, no localPatterns; asset-prefix: a path assetPrefix;
# asset-prefix-url: an absolute one), generating its images first, and runs
# tests/compat/image.mjs against the first two (with --browser,
# tests/browser/image.mjs too), tests/compat/image-https.mjs against the
# default build (HTTPS upstreams with a test CA made for the run) and
# tests/compat/image-asset-prefix.mjs against the assetPrefix builds. The suites start their own deterministic image upstream on a port
# fixed at build time (remotePatterns are compiled in).
# --only-images runs the --images part alone (no base fixture build or suites).
# --pages builds fixtures/next-pages (a Pages Router application with a
# proxy) three times (default, basePath, trailingSlash) and runs
# tests/compat/pages.mjs on each, tests/compat/pages-isolation.mjs against
# both servers and tests/compat/pages-reliability.mjs (NextRS) on the
# default build and, with --browser,
# tests/browser/pages.mjs on the default and basePath builds (--only-pages
# runs this part alone); then
# fixtures/next-hybrid (app/ and pages/ with a proxy) with
# tests/compat/hybrid.mjs and, with --browser, tests/browser/hybrid.mjs;
# then fixtures/next-pages-app-gip (a custom App with getInitialProps) with
# tests/compat/pages-app-gip.mjs and, with --browser,
# tests/browser/pages-app-gip.mjs;
# then fixtures/next-pages-i18n (Next's native i18n config) five times
# (default; no-detect: localeDetection false and no proxy; base-path:
# basePath with trailingSlash; domains: domain locales; asset-prefix: a
# path assetPrefix) with
# tests/compat/pages-i18n.mjs on each and, with --browser,
# tests/browser/pages-i18n.mjs on the default build; then
# fixtures/next-i18n-app (the same i18n config beside App Router routes)
# four times (default; domains; basePath with trailingSlash; a single
# locale) with tests/compat/i18n-app.mjs and, with
# --browser, tests/browser/i18n-app.mjs on the default build
# (--only-i18n runs this last part alone). With --adapter, the next-pages default build and
# next-hybrid are also built with the NextRS deployment adapter
# (NEXT_ADAPTER_PATH=packages/next-adapter/index.mjs, into .next-adapter)
# and compared again (next start serving the same adapter build).
# --og builds fixtures/next-og (next/og ImageResponse routes, dynamic
# metadata images and icons) and runs tests/compat/og.mjs: NextRS against
# next start with sharp made unresolvable (tests/compat/og-no-sharp.mjs, the
# WebAssembly renderer NextRS uses; same status, headers, image size and PNG
# bytes), next start with sharp alongside (same status, headers and image
# size), and an isolate replacement (--only-og runs this part alone).
# --deployment-id ID builds every fixture with NEXT_DEPLOYMENT_ID=ID (Next's
# deploymentId) and starts next start with it too, as a deployment would;
# NextRS takes it from the build. The base fixture then also runs
# tests/compat/deployment-id.mjs and, with --browser,
# tests/browser/deployment-id.mjs.
# Exits non-zero if any suite fails.
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
next_version=""
isolates=1
out=""
browser=0
cache_components=0
intercept=0
proxy=0
combinations=0
images=0
only_images=0
pages=0
only_pages=0
only_i18n=0
og=0
only_og=0
adapter=0
deployment_id=""
while [[ $# -gt 0 ]]; do
  case "$1" in
    --next) next_version="$2"; shift 2 ;;
    --isolates) isolates="$2"; shift 2 ;;
    --out) out="$2"; shift 2 ;;
    --browser) browser=1; shift ;;
    --cache-components) cache_components=1; shift ;;
    --intercept) intercept=1; shift ;;
    --proxy) proxy=1; shift ;;
    --proxy-combinations) combinations=1; shift ;;
    --images) images=1; shift ;;
    --only-images) images=1; only_images=1; shift ;;
    --pages) pages=1; shift ;;
    --only-pages) pages=1; only_pages=1; shift ;;
    --only-i18n) pages=1; only_pages=1; only_i18n=1; shift ;;
    --og) og=1; shift ;;
    --only-og) og=1; only_og=1; shift ;;
    --adapter) adapter=1; shift ;;
    --deployment-id) deployment_id="$2"; shift 2 ;;
    *) echo "unknown argument: $1" >&2; exit 2 ;;
  esac
done

if [[ -n "$deployment_id" ]]; then
  # Read by next build (deploymentId) and by next start's config.
  export NEXT_DEPLOYMENT_ID="$deployment_id"
fi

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

if [[ -z "$next_version" ]]; then
  project="$root/fixtures/next-app"
  (cd "$project" && npm ci --no-audit --no-fund --loglevel=error)
else
  work="$(mktemp -d)"
  project="$work/next-app"
  mkdir -p "$project"
  # Tracked files only: next-env.d.ts and .next are generated by the build
  # and absent from a clean checkout.
  (cd "$root/fixtures/next-app" && cp -r app next.config.ts tsconfig.json package.json package-lock.json "$project/")
  (cd "$project" && npm install --no-audit --no-fund --loglevel=error --save-exact "next@$next_version")
fi
out="${out:-$(mktemp -d)}"
mkdir -p "$out"
# Absolute: the steps below run from other directories.
out="$(cd "$out" && pwd)"

# 5100-5499 holds none of the Fetch standard's "bad ports", which Node's
# fetch refuses (a random 4190, ManageSieve, failed every next start fetch).
# A base whose ports are all free (and none of them a system listener such
# as systemd-resolved's LLMNR on 5355, which accepts but never answers).
port_in_use() { (exec 3<>"/dev/tcp/127.0.0.1/$1") 2>/dev/null; }
# NEXTRS_COMPAT_PORT_BASE fixes the first of the ten ports instead (to keep
# several runs on one host apart); they must be free.
for _ in $(seq 1 50); do
  base_port=${NEXTRS_COMPAT_PORT_BASE:-$((5100 + RANDOM % 600))}
  free=1
  for offset in $(seq 0 9); do
    if port_in_use $((base_port + offset)); then free=0; break; fi
  done
  [[ $free == 1 || -n "${NEXTRS_COMPAT_PORT_BASE:-}" ]] && break
done
if [[ -n "${NEXTRS_COMPAT_PORT_BASE:-}" && $free != 1 ]]; then
  echo "NEXTRS_COMPAT_PORT_BASE: ports $base_port-$((base_port + 9)) are not all free" >&2; exit 2
fi
next_port=$base_port
nextrs_port=$((base_port + 1))
# The data-fetching fixtures' upstream API (tests/compat/upstream.mjs), and
# a port nothing listens on, both allowed by NextRS's network policy.
# The upstream also keeps the Server Action suites' mutation ledger.
upstream_port=$((base_port + 2))
closed_port=$((base_port + 3))
export NEXTRS_UPSTREAM="http://127.0.0.1:$upstream_port"

# The base fixture and its suites are skipped by --only-images,
# --only-pages and --only-og; the Pages Router fixtures need the upstream too.
skip_base=0
[[ $only_images == 1 || $only_pages == 1 || $only_og == 1 ]] && skip_base=1
if [[ $only_images != 1 && $only_og != 1 ]]; then
node "$root/tests/compat/upstream.mjs" --port "$upstream_port" > "$out/upstream.log" 2>&1 &
pids+=($!)
fi

if [[ $skip_base != 1 ]]; then

# The upstream runs during the build too: the ISR fixtures fetch from it
# when they are prerendered, as applications fetch their data at build time.
(cd "$project" && rm -rf .next && NEXT_TELEMETRY_DISABLED=1 npx next build > "$out/build.log" 2>&1) || {
  tail -40 "$out/build.log"; exit 1;
}
installed="$(node -p "require('$project/node_modules/next/package.json').version")"
echo "Next.js $installed built ($(cat "$project/.next/BUILD_ID"))"
fi


next_pid=""
nextrs_pid=""
start_servers() {
  # A server left over from a previous start would answer instead of the
  # one started now (and the new one would fail to bind): refuse.
  for port in "$next_port" "$nextrs_port"; do
    if curl -s --max-time 2 -o /dev/null "http://127.0.0.1:$port/"; then
      echo "port $port is still in use before starting the servers" >&2; exit 1
    fi
  done
  # next start runs as npx's child: give it its own process group (setsid
  # execs in place, so the group id is this pid) and signal the group.
  (cd "$project" && NEXT_TELEMETRY_DISABLED=1 exec setsid npx next start -H 127.0.0.1 -p "$next_port") >> "$out/next-start.log" 2>&1 &
  next_pid=$!
  pids+=($next_pid)
  # Short stall and request deadlines: the Server Action suite checks what
  # happens to a mutation when they fire. No other suite comes near them.
  "$nextrs" start "$project" --port "$nextrs_port" --pass-forwarded-headers --js-runtime embedded-v8 --isolates "$isolates" \
    --js-stall-timeout 3 --request-timeout 15 \
    --js-env NEXTRS_UPSTREAM --net-allow "http://127.0.0.1:$upstream_port" \
    --net-allow "http://127.0.0.1:$closed_port" --net-allow-addr 127.0.0.1 \
    --cache-dir "$out/nextrs-cache" >> "$out/nextrs.log" 2>&1 &
  nextrs_pid=$!
  pids+=($nextrs_pid)
  for port in "$next_port" "$nextrs_port"; do
    for _ in $(seq 1 120); do
      curl -sf --max-time 2 -o /dev/null "http://127.0.0.1:$port/api/health" && break
      sleep 0.25
    done
    curl -sf --max-time 2 -o /dev/null "http://127.0.0.1:$port/api/health" || { echo "server on $port did not start" >&2; tail -20 "$out"/*.log; exit 1; }
  done
}
stop_servers() {
  kill -TERM -- "-$next_pid" 2>/dev/null || kill -TERM "$next_pid" 2>/dev/null || true
  kill -TERM "$nextrs_pid" 2>/dev/null || true
  # Wait for both ports to close; escalate, and fail rather than let a
  # later start talk to a server that is still running.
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
    if curl -s --max-time 2 -o /dev/null "http://127.0.0.1:$port/"; then
      echo "a server on port $port did not stop" >&2; exit 1
    fi
  done
  wait "$next_pid" "$nextrs_pid" 2>/dev/null || true
}
[[ $skip_base != 1 ]] && start_servers

baseline="http://127.0.0.1:$next_port"
candidate="http://127.0.0.1:$nextrs_port"
status=0
run() {
  local name="$1"; shift
  if node "$@" > "$out/$name.txt" 2>&1; then
    echo "PASS  $name"
  else
    echo "FAIL  $name"; tail -25 "$out/$name.txt"; status=1
  fi
}
cd "$root"
if [[ $skip_base != 1 ]]; then
run compare   tests/compat/compare.mjs   --baseline "$baseline" --candidate "$candidate" --project "$project" --json "$out/compare.json"
run semantic  tests/compat/semantic.mjs  --baseline "$baseline" --candidate "$candidate" --json "$out/semantic.json"
run streaming tests/compat/streaming.mjs --target "$candidate" --runs 20
run streaming-gzip tests/compat/streaming.mjs --target "$candidate" --runs 20 --encoding gzip
run isolation tests/compat/isolation.mjs --target "$candidate" --requests 1200 --concurrency 64 --aborts 20 --json "$out/isolation.json"
run features  tests/compat/features.mjs  --target "$candidate" --requests 600 --concurrency 64 --json "$out/features.json"
run data      tests/compat/data.mjs      --baseline "$baseline" --candidate "$candidate" --upstream "$NEXTRS_UPSTREAM" --closed-port "$closed_port" --json "$out/data.json"
run actions   tests/compat/actions.mjs   --baseline "$baseline" --candidate "$candidate" --upstream "$NEXTRS_UPSTREAM" \
  --project "$project" --stall-ms 3000 --request-timeout-ms 15000 --json "$out/actions.json"
run isr       tests/compat/isr.mjs       --baseline "$baseline" --candidate "$candidate" --upstream "$NEXTRS_UPSTREAM" \
  --project "$project" --isolates "$isolates" --json "$out/isr.json"
if [[ $browser == 1 ]]; then
  run browser tests/browser/actions.mjs --baseline "$baseline" --candidate "$candidate" --upstream "$NEXTRS_UPSTREAM" --json "$out/browser.json"
fi
if [[ -n "$deployment_id" ]]; then
  run deployment-id tests/compat/deployment-id.mjs --baseline "$baseline" --candidate "$candidate" \
    --deployment-id "$deployment_id" --json "$out/deployment-id.json"
  if [[ $browser == 1 ]]; then
    run browser-deployment-id tests/browser/deployment-id.mjs --baseline "$baseline" --candidate "$candidate" \
      --deployment-id "$deployment_id" --json "$out/browser-deployment-id.json"
  fi
fi
# 0.1.0-rc.2 HTTP changes: RSC requests to route handlers, byte ranges and
# the gzip cache of immutable responses.
run http-rc2 tests/compat/http-rc2.mjs --baseline "$baseline" --candidate "$candidate" --project "$project" --json "$out/http-rc2.json"
# The same feature checks against next start: the reference must pass too.
run features-next-start tests/compat/features.mjs --target "$baseline" --requests 600 --concurrency 64 --json "$out/features-next-start.json"

# Data cache persistence: prepare, restart both servers, verify.
restart_ns="restart-$RANDOM"
node tests/compat/restart.mjs --phase prepare --ns "$restart_ns" --baseline "$baseline" --candidate "$candidate" \
  --upstream "$NEXTRS_UPSTREAM" --json "$out/restart-prepare.json" > "$out/restart.txt" 2>&1
sleep 1
stop_servers
start_servers
run restart   tests/compat/restart.mjs   --phase verify --ns "$restart_ns" --baseline "$baseline" --candidate "$candidate" --upstream "$NEXTRS_UPSTREAM" --prepared "$out/restart-prepare.json" --json "$out/restart.json"
fi

if [[ $cache_components == 1 ]]; then
  stop_servers
  if [[ -z "$next_version" ]]; then
    project="$root/fixtures/next-cache-components"
    (cd "$project" && npm ci --no-audit --no-fund --loglevel=error)
  else
    project="$work/next-cache-components"
    mkdir -p "$project"
    (cd "$root/fixtures/next-cache-components" && cp -r app next.config.ts tsconfig.json package.json package-lock.json "$project/")
    (cd "$project" && npm install --no-audit --no-fund --loglevel=error --save-exact "next@$next_version")
  fi
  (cd "$project" && rm -rf .next && NEXT_TELEMETRY_DISABLED=1 npx next build > "$out/build-cache-components.log" 2>&1) || {
    tail -40 "$out/build-cache-components.log"; exit 1;
  }
  start_servers
  run cache-components tests/compat/cache-components.mjs --baseline "$baseline" --candidate "$candidate" \
    --upstream "$NEXTRS_UPSTREAM" --project "$project" --isolates "$isolates" --json "$out/cache-components.json"
  run cache-private tests/compat/cache-private.mjs --baseline "$baseline" --candidate "$candidate" \
    --upstream "$NEXTRS_UPSTREAM" --cache-dir "$out/nextrs-cache" --json "$out/cache-private.json"
  run cache-intercept tests/compat/cache-intercept.mjs --baseline "$baseline" --candidate "$candidate" \
    --json "$out/cache-intercept.json"
  cc_ns="cc-$RANDOM"
  node tests/compat/cache-components.mjs --phase prepare --ns "$cc_ns" --baseline "$baseline" --candidate "$candidate" \
    --upstream "$NEXTRS_UPSTREAM" --project "$project" --json "$out/cc-restart-prepare.json" > "$out/cc-restart.txt" 2>&1
  stop_servers
  start_servers
  node tests/compat/cache-components.mjs --phase verify --ns "$cc_ns" --baseline "$baseline" --candidate "$candidate" \
    --upstream "$NEXTRS_UPSTREAM" --project "$project" --prepared "$out/cc-restart-prepare.json" --json "$out/cc-restart.json" >> "$out/cc-restart.txt" 2>&1
  tail -1 "$out/cc-restart.txt"

  # Custom cache handlers (fixtures/next-cache-handlers): three builds,
  # each served fresh (handler state is in memory). NextRS runs one
  # isolate here: a handler's module state is per isolate, as it is per
  # process in next start, so more isolates are more instances to it.
  stop_servers
  if [[ -z "$next_version" ]]; then
    project="$root/fixtures/next-cache-handlers"
    (cd "$project" && npm ci --no-audit --no-fund --loglevel=error)
  else
    project="$work/next-cache-handlers"
    mkdir -p "$project"
    (cd "$root/fixtures/next-cache-handlers" && cp -r app cache-handlers next.config.ts tsconfig.json package.json package-lock.json "$project/")
    (cd "$project" && npm install --no-audit --no-fund --loglevel=error --save-exact "next@$next_version")
  fi
  for variant in default no-memory legacy-only; do
    dist=".next"; [[ $variant != default ]] && dist=".next-$variant"
    (cd "$project" && rm -rf "$dist" && NEXTRS_VARIANT="$variant" NEXT_TELEMETRY_DISABLED=1 npx next build > "$out/build-cache-handlers-$variant.log" 2>&1) || {
      tail -40 "$out/build-cache-handlers-$variant.log"; exit 1;
    }
    for port in "$next_port" "$nextrs_port"; do
      if curl -s --max-time 2 -o /dev/null "http://127.0.0.1:$port/"; then echo "port $port is still in use" >&2; exit 1; fi
    done
    (cd "$project" && NEXTRS_VARIANT="$variant" NEXT_TELEMETRY_DISABLED=1 exec setsid npx next start -H 127.0.0.1 -p "$next_port") >> "$out/next-start-cache-handlers.log" 2>&1 &
    next_pid=$!
    pids+=($next_pid)
    # The stall timeout and metrics listener serve the recycling step below.
    handlers_metrics="http://127.0.0.1:$((base_port + 4))/metrics.json"
    "$nextrs" start "$project/$dist" --port "$nextrs_port" --pass-forwarded-headers --js-runtime embedded-v8 --isolates 1 \
      --js-stall-timeout 2 --metrics-addr "127.0.0.1:$((base_port + 4))" \
      --js-env NEXTRS_UPSTREAM --net-allow "http://127.0.0.1:$upstream_port" --net-allow-addr 127.0.0.1 \
      >> "$out/nextrs-cache-handlers.log" 2>&1 &
    nextrs_pid=$!
    pids+=($nextrs_pid)
    for port in "$next_port" "$nextrs_port"; do
      for _ in $(seq 1 120); do
        curl -sf --max-time 2 -o /dev/null "http://127.0.0.1:$port/api/health" && break
        sleep 0.25
      done
      curl -sf --max-time 2 -o /dev/null "http://127.0.0.1:$port/api/health" || { echo "server on $port did not start" >&2; tail -20 "$out"/*cache-handlers.log; exit 1; }
    done
    run "cache-handlers-$variant" tests/compat/cache-handlers.mjs --baseline "$baseline" --candidate "$candidate" \
      --upstream "$NEXTRS_UPSTREAM" --variant "$variant" --json "$out/cache-handlers-$variant.json"
    if [[ $variant == default ]]; then
      # Custom handlers across isolate recycling: a stall past
      # --js-stall-timeout makes NextRS replace its isolate, which must load
      # the handlers again and start with their state empty, as next start
      # does after a restart. Then the whole suite again, against a
      # restarted next start; exactly one replacement may have happened.
      generation() { curl -sf --max-time 5 "$handlers_metrics" | node -e 'let d="";process.stdin.on("data",c=>d+=c).on("end",()=>console.log(JSON.parse(d).executors[0].generation))'; }
      gen0=$(generation || true)
      spun=$(curl -s --max-time 30 -o /dev/null -w '%{http_code}' "$candidate/api/spin?ms=6000" || true)
      gen1=""
      for _ in $(seq 1 120); do
        gen1=$(generation || true)
        [[ -n $gen1 && $gen1 -gt $gen0 ]] && curl -sf --max-time 2 -o /dev/null "$candidate/api/health" && break
        sleep 0.25
      done
      kill -TERM -- "-$next_pid" 2>/dev/null || kill -TERM "$next_pid" 2>/dev/null || true
      for _ in $(seq 1 80); do curl -s --max-time 2 -o /dev/null "$baseline/" || break; sleep 0.25; done
      if curl -s --max-time 2 -o /dev/null "$baseline/"; then echo "next start on $next_port did not stop" >&2; exit 1; fi
      (cd "$project" && NEXTRS_VARIANT="$variant" NEXT_TELEMETRY_DISABLED=1 exec setsid npx next start -H 127.0.0.1 -p "$next_port") >> "$out/next-start-cache-handlers.log" 2>&1 &
      next_pid=$!
      pids+=($next_pid)
      for _ in $(seq 1 120); do curl -sf --max-time 2 -o /dev/null "$baseline/api/health" && break; sleep 0.25; done
      if [[ $gen1 == $((gen0 + 1)) ]]; then
        echo "PASS  cache-handlers-recycle (isolate generation $gen0 -> $gen1, stalled request answered $spun)"
        run "cache-handlers-default-recycled" tests/compat/cache-handlers.mjs --baseline "$baseline" --candidate "$candidate" \
          --upstream "$NEXTRS_UPSTREAM" --variant default --json "$out/cache-handlers-default-recycled.json"
        gen2=$(generation || true)
        if [[ $gen2 == "$gen1" ]]; then echo "PASS  cache-handlers-recycle-stable (no further replacement)"
        else echo "FAIL  cache-handlers-recycle-stable (generation $gen1 -> $gen2)"; status=1; fi
      else
        echo "FAIL  cache-handlers-recycle (isolate generation $gen0 -> ${gen1:-none}, stalled request answered $spun)"; status=1
      fi
    fi
    stop_servers
  done
fi

if [[ $intercept == 1 ]]; then
  stop_servers
  if [[ -z "$next_version" ]]; then
    project="$root/fixtures/next-intercept"
    (cd "$project" && npm ci --no-audit --no-fund --loglevel=error)
  else
    project="$work/next-intercept"
    mkdir -p "$project"
    (cd "$root/fixtures/next-intercept" && cp -r app proxy.ts next.config.ts tsconfig.json package.json package-lock.json "$project/")
    (cd "$project" && npm install --no-audit --no-fund --loglevel=error --save-exact "next@$next_version")
  fi
  for variant in default base-path; do
    dist=".next"; prefix=""
    [[ $variant != default ]] && dist=".next-$variant" && prefix="/base"
    (cd "$project" && rm -rf "$dist" && NEXTRS_VARIANT="$variant" NEXT_TELEMETRY_DISABLED=1 npx next build > "$out/build-intercept-$variant.log" 2>&1) || {
      tail -40 "$out/build-intercept-$variant.log"; exit 1;
    }
    for port in "$next_port" "$nextrs_port"; do
      if curl -s --max-time 2 -o /dev/null "http://127.0.0.1:$port/"; then echo "port $port is still in use" >&2; exit 1; fi
    done
    (cd "$project" && NEXTRS_VARIANT="$variant" NEXT_TELEMETRY_DISABLED=1 exec setsid npx next start -H 127.0.0.1 -p "$next_port") >> "$out/next-start-intercept.log" 2>&1 &
    next_pid=$!
    pids+=($next_pid)
    "$nextrs" start "$project/$dist" --port "$nextrs_port" --pass-forwarded-headers --js-runtime embedded-v8 --isolates "$isolates" \
      --js-stall-timeout 3 --request-timeout 15 >> "$out/nextrs-intercept.log" 2>&1 &
    nextrs_pid=$!
    pids+=($nextrs_pid)
    for port in "$next_port" "$nextrs_port"; do
      for _ in $(seq 1 120); do
        curl -sf --max-time 2 -o /dev/null "http://127.0.0.1:$port$prefix/api/health" && break
        sleep 0.25
      done
      curl -sf --max-time 2 -o /dev/null "http://127.0.0.1:$port$prefix/api/health" || { echo "server on $port did not start" >&2; tail -20 "$out"/*intercept.log; exit 1; }
    done
    run "intercept-$variant" tests/compat/intercept.mjs --baseline "$baseline" --candidate "$candidate" \
      --base-path "$prefix" --json "$out/intercept-$variant.json"
    if [[ $browser == 1 ]]; then
      run "browser-intercept-$variant" tests/browser/intercept.mjs --baseline "$baseline" --candidate "$candidate" \
        --base-path "$prefix" --json "$out/browser-intercept-$variant.json"
    fi
    stop_servers
  done
fi

if [[ $proxy == 1 ]]; then
  stop_servers
  if [[ -z "$next_version" ]]; then
    project="$root/fixtures/next-proxy"
    (cd "$project" && npm ci --no-audit --no-fund --loglevel=error)
  else
    project="$work/next-proxy"
    mkdir -p "$project"
    (cd "$root/fixtures/next-proxy" && cp -r app public proxy.ts next.config.ts tsconfig.json package.json package-lock.json "$project/")
    (cd "$project" && npm install --no-audit --no-fund --loglevel=error --save-exact "next@$next_version")
  fi
  export NEXTRS_CLOSED_PORT="$closed_port"
  variants=(default base-path trailing-slash)
  [[ $combinations == 1 ]] && variants+=(base-path-trailing-slash asset-prefix case-sensitive)
  for variant in "${variants[@]}"; do
    dist=".next"; [[ $variant != default ]] && dist=".next-$variant"
    prefix=""; [[ $variant == base-path* ]] && prefix="/base"
    (cd "$project" && rm -rf "$dist" && NEXTRS_VARIANT="$variant" NEXT_TELEMETRY_DISABLED=1 npx next build > "$out/build-proxy-$variant.log" 2>&1) || {
      tail -40 "$out/build-proxy-$variant.log"; exit 1;
    }
    for port in "$next_port" "$nextrs_port"; do
      if curl -s --max-time 2 -o /dev/null "http://127.0.0.1:$port/"; then echo "port $port is still in use" >&2; exit 1; fi
    done
    (cd "$project" && NEXTRS_VARIANT="$variant" NEXT_TELEMETRY_DISABLED=1 exec setsid npx next start -H 0.0.0.0 -p "$next_port") >> "$out/next-start-proxy.log" 2>&1 &
    next_pid=$!
    pids+=($next_pid)
    "$nextrs" start "$project/$dist" --port "$nextrs_port" --pass-forwarded-headers --js-runtime embedded-v8 --isolates "$isolates" \
      --js-stall-timeout 3 --request-timeout 15 \
      --js-env NEXTRS_UPSTREAM --js-env NEXTRS_CLOSED_PORT --net-allow "http://127.0.0.1:$upstream_port" \
      --net-allow-addr 127.0.0.1 >> "$out/nextrs-proxy.log" 2>&1 &
    nextrs_pid=$!
    pids+=($nextrs_pid)
    for port in "$next_port" "$nextrs_port"; do
      for _ in $(seq 1 120); do
        curl -s --max-time 2 -o /dev/null "http://127.0.0.1:$port$prefix/api/health" && break
        sleep 0.25
      done
    done
    extra=()
    [[ $variant == default ]] && extra=(--request-timeout-ms 15000 --stall-ms 3000)
    run "proxy-$variant" tests/compat/proxy.mjs --baseline "$baseline" --candidate "$candidate" --upstream "$NEXTRS_UPSTREAM" \
      --dist "$project/$dist" --variant "$variant" "${extra[@]}" --json "$out/proxy-$variant.json"
    run "routing-config-$variant" tests/compat/routing-config.mjs --baseline "$baseline" --candidate "$candidate" \
      --variant "$variant" --json "$out/routing-config-$variant.json"
    if [[ $variant == asset-prefix || $variant == case-sensitive ]]; then
      run "config-flags-$variant" tests/compat/config-flags.mjs --baseline "$baseline" --candidate "$candidate" \
        --variant "$variant" --json "$out/config-flags-$variant.json"
    fi
    if [[ $browser == 1 && ( $variant == default || $variant == base-path ) ]]; then
      run "browser-proxy-$variant" tests/browser/proxy.mjs --baseline "$baseline" --candidate "$candidate" \
        --base-path "$prefix" --json "$out/browser-proxy-$variant.json"
    fi
    stop_servers
  done
fi

if [[ $pages == 1 && $only_i18n != 1 ]]; then
  stop_servers
  if [[ -z "$next_version" ]]; then
    project="$root/fixtures/next-pages"
    (cd "$project" && npm ci --no-audit --no-fund --loglevel=error)
  else
    project="$work/next-pages"
    mkdir -p "$project"
    (cd "$root/fixtures/next-pages" && cp -r pages styles lib proxy.ts next.config.ts tsconfig.json package.json package-lock.json "$project/")
    (cd "$project" && npm install --no-audit --no-fund --loglevel=error --save-exact "next@$next_version")
  fi
  [[ $only_pages == 1 ]] && installed="$(node -p "require('$project/node_modules/next/package.json').version")"
  pages_variants="default base-path trailing-slash"
  [[ $adapter == 1 ]] && pages_variants="$pages_variants adapter"
  for variant in $pages_variants; do
    dist=".next"; [[ $variant != default ]] && dist=".next-$variant"
    prefix=""; [[ $variant == base-path ]] && prefix="/base"
    # adapter: the default configuration built with NextRS's deployment
    # adapter, compared as the default build.
    adapter_env=""; suite_variant="$variant"
    if [[ $variant == adapter ]]; then adapter_env="$root/packages/next-adapter/index.mjs"; suite_variant=default; fi
    # The ISR page fetches the upstream when it is prerendered.
    (cd "$project" && rm -rf "$dist" && env NEXTRS_VARIANT="$variant" ${adapter_env:+NEXT_ADAPTER_PATH="$adapter_env"} NEXT_TELEMETRY_DISABLED=1 npx next build > "$out/build-pages-$variant.log" 2>&1) || {
      tail -40 "$out/build-pages-$variant.log"; exit 1;
    }
    for port in "$next_port" "$nextrs_port"; do
      if curl -s --max-time 2 -o /dev/null "http://127.0.0.1:$port/"; then echo "port $port is still in use" >&2; exit 1; fi
    done
    # 0.0.0.0, as for the proxy fixture: the build has a proxy.
    (cd "$project" && NEXTRS_VARIANT="$variant" NEXT_TELEMETRY_DISABLED=1 exec setsid npx next start -H 0.0.0.0 -p "$next_port") >> "$out/next-start-pages.log" 2>&1 &
    next_pid=$!
    pids+=($next_pid)
    "$nextrs" start "$project/$dist" --port "$nextrs_port" --pass-forwarded-headers --js-runtime embedded-v8 --isolates "$isolates" \
      --js-stall-timeout 3 --request-timeout 15 \
      --js-env NEXTRS_UPSTREAM --net-allow "http://127.0.0.1:$upstream_port" \
      --net-allow-addr 127.0.0.1 >> "$out/nextrs-pages.log" 2>&1 &
    nextrs_pid=$!
    pids+=($nextrs_pid)
    for port in "$next_port" "$nextrs_port"; do
      for _ in $(seq 1 120); do
        curl -s --max-time 2 -o /dev/null "http://127.0.0.1:$port$prefix/api/health" && break
        sleep 0.25
      done
    done
    run "pages-$variant" tests/compat/pages.mjs --baseline "$baseline" --candidate "$candidate" --upstream "$NEXTRS_UPSTREAM" \
      --dist "$project/$dist" --variant "$suite_variant" --json "$out/pages-$variant.json"
    if [[ $variant == default ]]; then
      run pages-isolation tests/compat/pages-isolation.mjs --target "$candidate" --upstream "$NEXTRS_UPSTREAM" \
        --dist "$project/$dist" --requests 1200 --concurrency 64 --aborts 20 --json "$out/pages-isolation.json"
      run pages-isolation-next-start tests/compat/pages-isolation.mjs --target "$baseline" --upstream "$NEXTRS_UPSTREAM" \
        --dist "$project/$dist" --requests 1200 --concurrency 64 --aborts 20 --json "$out/pages-isolation-next-start.json"
      # NextRS only, on its own port: stalls, the heap limit, no replay,
      # graceful shutdown.
      run pages-reliability tests/compat/pages-reliability.mjs --nextrs "$nextrs" --project "$project" \
        --upstream "$NEXTRS_UPSTREAM" --port "$((base_port + 8))" --json "$out/pages-reliability.json"
    fi
    if [[ $browser == 1 && ( $variant == default || $variant == base-path || $variant == adapter ) ]]; then
      run "browser-pages-$variant" tests/browser/pages.mjs --baseline "$baseline" --candidate "$candidate" \
        --base-path "$prefix" --json "$out/browser-pages-$variant.json"
    fi
    stop_servers
  done
  if [[ -z "$next_version" ]]; then
    project="$root/fixtures/next-hybrid"
    (cd "$project" && npm ci --no-audit --no-fund --loglevel=error)
  else
    project="$work/next-hybrid"
    mkdir -p "$project"
    (cd "$root/fixtures/next-hybrid" && cp -r app pages public proxy.ts next.config.ts tsconfig.json package.json package-lock.json "$project/")
    (cd "$project" && npm install --no-audit --no-fund --loglevel=error --save-exact "next@$next_version")
  fi
  hybrid_variants="default"
  [[ $adapter == 1 ]] && hybrid_variants="default adapter"
  for variant in $hybrid_variants; do
    dist=".next"; name="hybrid"; adapter_env=""; variant_env=""
    if [[ $variant == adapter ]]; then
      dist=".next-adapter"; name="hybrid-adapter"; adapter_env="$root/packages/next-adapter/index.mjs"; variant_env=adapter
    fi
    (cd "$project" && rm -rf "$dist" && env ${variant_env:+NEXTRS_VARIANT="$variant_env"} ${adapter_env:+NEXT_ADAPTER_PATH="$adapter_env"} NEXT_TELEMETRY_DISABLED=1 npx next build > "$out/build-$name.log" 2>&1) || {
      tail -40 "$out/build-$name.log"; exit 1;
    }
    (cd "$project" && exec env ${variant_env:+NEXTRS_VARIANT="$variant_env"} NEXT_TELEMETRY_DISABLED=1 setsid npx next start -H 0.0.0.0 -p "$next_port") >> "$out/next-start-$name.log" 2>&1 &
    next_pid=$!
    pids+=($next_pid)
    "$nextrs" start "$project/$dist" --port "$nextrs_port" --pass-forwarded-headers --js-runtime embedded-v8 --isolates "$isolates" \
      --js-stall-timeout 3 --request-timeout 15 >> "$out/nextrs-$name.log" 2>&1 &
    nextrs_pid=$!
    pids+=($nextrs_pid)
    for port in "$next_port" "$nextrs_port"; do
      for _ in $(seq 1 120); do
        curl -s --max-time 2 -o /dev/null "http://127.0.0.1:$port/api/health" && break
        sleep 0.25
      done
    done
    run "$name" tests/compat/hybrid.mjs --baseline "$baseline" --candidate "$candidate" --dist "$project/$dist" --json "$out/$name.json"
    if [[ $browser == 1 ]]; then
      run "browser-$name" tests/browser/hybrid.mjs --baseline "$baseline" --candidate "$candidate" --json "$out/browser-$name.json"
    fi
    stop_servers
  done

  if [[ -z "$next_version" ]]; then
    project="$root/fixtures/next-pages-app-gip"
    (cd "$project" && npm ci --no-audit --no-fund --loglevel=error)
  else
    project="$work/next-pages-app-gip"
    mkdir -p "$project"
    (cd "$root/fixtures/next-pages-app-gip" && cp -r pages lib next.config.ts tsconfig.json package.json package-lock.json "$project/")
    (cd "$project" && npm install --no-audit --no-fund --loglevel=error --save-exact "next@$next_version")
  fi
  (cd "$project" && rm -rf .next && NEXT_TELEMETRY_DISABLED=1 npx next build > "$out/build-app-gip.log" 2>&1) || {
    tail -40 "$out/build-app-gip.log"; exit 1;
  }
  (cd "$project" && NEXT_TELEMETRY_DISABLED=1 exec setsid npx next start -H 127.0.0.1 -p "$next_port") >> "$out/next-start-app-gip.log" 2>&1 &
  next_pid=$!
  pids+=($next_pid)
  "$nextrs" start "$project/.next" --port "$nextrs_port" --pass-forwarded-headers --js-runtime embedded-v8 --isolates "$isolates" \
    --js-stall-timeout 3 --request-timeout 15 --js-env NEXTRS_UPSTREAM --net-allow "http://127.0.0.1:$upstream_port" \
    --net-allow-addr 127.0.0.1 >> "$out/nextrs-app-gip.log" 2>&1 &
  nextrs_pid=$!
  pids+=($nextrs_pid)
  for port in "$next_port" "$nextrs_port"; do
    for _ in $(seq 1 120); do
      curl -s --max-time 2 -o /dev/null "http://127.0.0.1:$port/api/health" && break
      sleep 0.25
    done
  done
  run pages-app-gip tests/compat/pages-app-gip.mjs --baseline "$baseline" --candidate "$candidate" --dist "$project/.next" --json "$out/pages-app-gip.json"
  if [[ $browser == 1 ]]; then
    run browser-pages-app-gip tests/browser/pages-app-gip.mjs --baseline "$baseline" --candidate "$candidate" --json "$out/browser-pages-app-gip.json"
  fi
  stop_servers
fi

if [[ $pages == 1 ]]; then
  stop_servers
  if [[ -z "$next_version" ]]; then
    project="$root/fixtures/next-pages-i18n"
    (cd "$project" && npm ci --no-audit --no-fund --loglevel=error)
  else
    project="$work/next-pages-i18n"
    mkdir -p "$project"
    (cd "$root/fixtures/next-pages-i18n" && cp -r pages lib proxy.mw.ts next.config.ts tsconfig.json package.json package-lock.json "$project/")
    (cd "$project" && npm install --no-audit --no-fund --loglevel=error --save-exact "next@$next_version")
  fi
  [[ $only_i18n == 1 ]] && installed="$(node -p "require('$project/node_modules/next/package.json').version")"
  i18n_variants="default no-detect base-path domains asset-prefix"
  [[ $adapter == 1 ]] && i18n_variants="$i18n_variants adapter"
  for variant in $i18n_variants; do
    dist=".next"; [[ $variant != default ]] && dist=".next-$variant"
    prefix=""; [[ $variant == base-path ]] && prefix="/base"
    # adapter: the default configuration built with NextRS's deployment
    # adapter, compared as the default build.
    adapter_env=""; suite_variant="$variant"
    if [[ $variant == adapter ]]; then adapter_env="$root/packages/next-adapter/index.mjs"; suite_variant=default; fi
    # A fresh build per run: next start writes pages it generates at
    # runtime into the build directory and serves them after a restart.
    (cd "$project" && rm -rf "$dist" && env NEXTRS_VARIANT="$variant" ${adapter_env:+NEXT_ADAPTER_PATH="$adapter_env"} NEXT_TELEMETRY_DISABLED=1 npx next build > "$out/build-i18n-$variant.log" 2>&1) || {
      tail -40 "$out/build-i18n-$variant.log"; exit 1;
    }
    for port in "$next_port" "$nextrs_port"; do
      if curl -s --max-time 2 -o /dev/null "http://127.0.0.1:$port/"; then echo "port $port is still in use" >&2; exit 1; fi
    done
    # Each server counts its own ISR regenerations (NEXTRS_SIDE keys them).
    (cd "$project" && NEXTRS_VARIANT="$variant" NEXTRS_SIDE=baseline NEXT_TELEMETRY_DISABLED=1 exec setsid npx next start -H 0.0.0.0 -p "$next_port") >> "$out/next-start-i18n.log" 2>&1 &
    next_pid=$!
    pids+=($next_pid)
    NEXTRS_SIDE=candidate "$nextrs" start "$project/$dist" --port "$nextrs_port" --pass-forwarded-headers --js-runtime embedded-v8 --isolates "$isolates" \
      --js-stall-timeout 3 --request-timeout 15 \
      --js-env NEXTRS_UPSTREAM --js-env NEXTRS_SIDE --net-allow "http://127.0.0.1:$upstream_port" \
      --net-allow-addr 127.0.0.1 >> "$out/nextrs-i18n.log" 2>&1 &
    nextrs_pid=$!
    pids+=($nextrs_pid)
    for port in "$next_port" "$nextrs_port"; do
      for _ in $(seq 1 120); do
        curl -s --max-time 2 -o /dev/null "http://127.0.0.1:$port$prefix/api/whoami" && break
        sleep 0.25
      done
    done
    run "pages-i18n-$variant" tests/compat/pages-i18n.mjs --baseline "$baseline" --candidate "$candidate" --upstream "$NEXTRS_UPSTREAM" \
      --dist "$project/$dist" --variant "$suite_variant" --json "$out/pages-i18n-$variant.json"
    if [[ $browser == 1 && $variant == default ]]; then
      run browser-pages-i18n tests/browser/pages-i18n.mjs --baseline "$baseline" --candidate "$candidate" --json "$out/browser-pages-i18n.json"
    fi
    stop_servers
  done

  # Next's i18n config beside App Router routes (fixtures/next-i18n-app).
  if [[ -z "$next_version" ]]; then
    project="$root/fixtures/next-i18n-app"
    (cd "$project" && npm ci --no-audit --no-fund --loglevel=error)
  else
    project="$work/next-i18n-app"
    mkdir -p "$project"
    (cd "$root/fixtures/next-i18n-app" && cp -r app pages lib proxy.ts next.config.ts tsconfig.json package.json package-lock.json "$project/")
    (cd "$project" && npm install --no-audit --no-fund --loglevel=error --save-exact "next@$next_version")
  fi
  for variant in default domains base-path-slash single-locale; do
    dist=".next"; [[ $variant != default ]] && dist=".next-$variant"
    health="/api/health"; [[ $variant == base-path-slash ]] && health="/base/api/health/"
    (cd "$project" && rm -rf "$dist" && NEXTRS_VARIANT="$variant" NEXT_TELEMETRY_DISABLED=1 npx next build > "$out/build-i18n-app-$variant.log" 2>&1) || {
      tail -40 "$out/build-i18n-app-$variant.log"; exit 1;
    }
    for port in "$next_port" "$nextrs_port"; do
      if curl -s --max-time 2 -o /dev/null "http://127.0.0.1:$port/"; then echo "port $port is still in use" >&2; exit 1; fi
    done
    (cd "$project" && NEXTRS_VARIANT="$variant" NEXT_TELEMETRY_DISABLED=1 exec setsid npx next start -H 127.0.0.1 -p "$next_port") >> "$out/next-start-i18n-app.log" 2>&1 &
    next_pid=$!
    pids+=($next_pid)
    "$nextrs" start "$project/$dist" --port "$nextrs_port" --pass-forwarded-headers --js-runtime embedded-v8 --isolates "$isolates" \
      --js-stall-timeout 3 --request-timeout 15 >> "$out/nextrs-i18n-app.log" 2>&1 &
    nextrs_pid=$!
    pids+=($nextrs_pid)
    for port in "$next_port" "$nextrs_port"; do
      for _ in $(seq 1 120); do
        curl -sf --max-time 2 -o /dev/null "http://127.0.0.1:$port$health" && break
        sleep 0.25
      done
      curl -sf --max-time 2 -o /dev/null "http://127.0.0.1:$port$health" || { echo "server on $port did not start" >&2; tail -20 "$out"/*i18n-app.log; exit 1; }
    done
    run "i18n-app-$variant" tests/compat/i18n-app.mjs --baseline "$baseline" --candidate "$candidate" \
      --variant "$variant" --json "$out/i18n-app-$variant.json"
    if [[ $browser == 1 && $variant == default ]]; then
      run browser-i18n-app tests/browser/i18n-app.mjs --baseline "$baseline" --candidate "$candidate" --json "$out/browser-i18n-app.json"
    fi
    stop_servers
  done
fi

if [[ $images == 1 ]]; then
  stop_servers
  if [[ -z "$next_version" ]]; then
    project="$root/fixtures/next-image"
    (cd "$project" && npm ci --no-audit --no-fund --loglevel=error)
  else
    project="$work/next-image"
    mkdir -p "$project"
    (cd "$root/fixtures/next-image" && cp -r app scripts next.config.ts tsconfig.json package.json package-lock.json "$project/")
    (cd "$project" && npm install --no-audit --no-fund --loglevel=error --save-exact "next@$next_version")
  fi
  [[ $only_images == 1 ]] && installed="$(node -p "require('$project/node_modules/next/package.json').version")"
  image_port=$((base_port + 4))
  # HTTPS upstreams on +5 (test CA) and +6 (untrusted CA); a CDN stand-in
  # for the absolute assetPrefix build on +7. Certificates are made for this
  # run; next start trusts the test CA through NODE_EXTRA_CA_CERTS, NextRS
  # through --net-ca-file.
  https_port=$((base_port + 5))
  cdn_port=$((base_port + 7))
  export NEXTRS_IMAGE_UPSTREAM_PORT="$image_port" NEXTRS_IMAGE_HTTPS_PORT="$https_port" NEXTRS_IMAGE_CDN_PORT="$cdn_port"
  certs="$out/certs"
  "$root/tests/compat/image-certs.sh" "$certs" > /dev/null
  (cd "$project" && node scripts/make-images.mjs > "$out/make-images.log" 2>&1) || { tail -20 "$out/make-images.log"; exit 1; }
  for variant in default alt asset-prefix asset-prefix-url; do
    dist=".next"; [[ $variant != default ]] && dist=".next-$variant"
    prefix=""; [[ $variant == alt ]] && prefix="/base"
    (cd "$project" && rm -rf "$dist" && NEXTRS_VARIANT="$variant" NEXT_TELEMETRY_DISABLED=1 npx next build > "$out/build-image-$variant.log" 2>&1) || {
      tail -40 "$out/build-image-$variant.log"; exit 1;
    }
    for port in "$next_port" "$nextrs_port"; do
      if curl -s --max-time 2 -o /dev/null "http://127.0.0.1:$port/"; then echo "port $port is still in use" >&2; exit 1; fi
    done
    (cd "$project" && NEXTRS_VARIANT="$variant" NEXT_TELEMETRY_DISABLED=1 NODE_EXTRA_CA_CERTS="$certs/test-ca.pem" \
      exec setsid npx next start -H 127.0.0.1 -p "$next_port") >> "$out/next-start-image.log" 2>&1 &
    next_pid=$!
    pids+=($next_pid)
    "$nextrs" start "$project/$dist" --port "$nextrs_port" --pass-forwarded-headers --js-runtime embedded-v8 --isolates "$isolates" \
      --net-allow "http://127.0.0.1:$image_port" --net-allow "https://localhost:$https_port" \
      --net-allow "https://127.0.0.1:$https_port" --net-allow "https://localhost:$((https_port + 1))" \
      --net-allow "http://127.0.0.1:$cdn_port" --net-allow-addr 127.0.0.1 --net-allow-addr ::1 --net-ca-file "$certs/test-ca.pem" \
      >> "$out/nextrs-image.log" 2>&1 &
    nextrs_pid=$!
    pids+=($nextrs_pid)
    for port in "$next_port" "$nextrs_port"; do
      for _ in $(seq 1 120); do
        curl -s --max-time 2 -o /dev/null "http://127.0.0.1:$port$prefix/second" && break
        sleep 0.25
      done
    done
    if [[ $variant == asset-prefix* ]]; then
      run "image-$variant" tests/compat/image-asset-prefix.mjs --baseline "$baseline" --candidate "$candidate" --project "$project" \
        --variant "$variant" --upstream-port "$image_port" --cdn-port "$cdn_port" --json "$out/image-$variant.json"
      stop_servers
      continue
    fi
    run "image-$variant" tests/compat/image.mjs --baseline "$baseline" --candidate "$candidate" --project "$project" \
      --variant "$variant" --upstream-port "$image_port" --json "$out/image-$variant.json"
    if [[ $variant == default ]]; then
      run "image-https" tests/compat/image-https.mjs --baseline "$baseline" --candidate "$candidate" --project "$project" \
        --certs "$certs" --upstream-port "$image_port" --https-port "$https_port" --json "$out/image-https.json"
    fi
    if [[ $browser == 1 ]]; then
      run "browser-image-$variant" tests/browser/image.mjs --baseline "$baseline" --candidate "$candidate" \
        --photos "$project/public/photos" --base-path "$prefix" --upstream-port "$image_port" --json "$out/browser-image-$variant.json"
    fi
    stop_servers
  done
fi

if [[ $og == 1 ]]; then
  stop_servers
  if [[ -z "$next_version" ]]; then
    project="$root/fixtures/next-og"
    (cd "$project" && npm ci --no-audit --no-fund --loglevel=error)
  else
    project="$work/next-og"
    mkdir -p "$project"
    (cd "$root/fixtures/next-og" && cp -r app next.config.ts tsconfig.json package.json package-lock.json "$project/")
    (cd "$project" && npm install --no-audit --no-fund --loglevel=error --save-exact "next@$next_version")
  fi
  [[ $only_og == 1 ]] && installed="$(node -p "require('$project/node_modules/next/package.json').version")"
  # /api/og-project-font reads a font from the project's own files, as
  # Next's documentation does; the font is next's own copy of Geist.
  mkdir -p "$project/assets"
  cp "$project/node_modules/next/dist/compiled/@vercel/og/Geist-Regular.ttf" "$project/assets/"
  (cd "$project" && rm -rf .next && NEXT_TELEMETRY_DISABLED=1 npx next build > "$out/build-og.log" 2>&1) || {
    tail -40 "$out/build-og.log"; exit 1;
  }
  [[ $only_og == 1 ]] && echo "Next.js $installed built ($(cat "$project/.next/BUILD_ID"))"
  og_metrics_port=$((base_port + 4))
  og_sharp_port=$((base_port + 5))
  for port in "$next_port" "$nextrs_port" "$og_metrics_port" "$og_sharp_port"; do
    if curl -s --max-time 2 -o /dev/null "http://127.0.0.1:$port/"; then echo "port $port is still in use" >&2; exit 1; fi
  done
  # The reference: next start with sharp made unresolvable, so @vercel/og
  # renders with its WebAssembly renderer, as under NextRS (the same
  # installation and build; only the resolution of `sharp` differs).
  (cd "$project" && NEXT_TELEMETRY_DISABLED=1 NODE_OPTIONS="${NODE_OPTIONS:+$NODE_OPTIONS }--import \"$root/tests/compat/og-no-sharp.mjs\"" \
    exec setsid npx next start -H 127.0.0.1 -p "$next_port") >> "$out/next-start-og.log" 2>&1 &
  next_pid=$!
  pids+=($next_pid)
  (cd "$project" && NEXT_TELEMETRY_DISABLED=1 exec setsid npx next start -H 127.0.0.1 -p "$og_sharp_port") >> "$out/next-start-og-sharp.log" 2>&1 &
  og_sharp_pid=$!
  pids+=($og_sharp_pid)
  # The metrics listener serves the isolate replacement (a request spinning
  # past the stall timeout). The default stall timeout: the renders of
  # concurrent requests in one isolate run one after another without
  # yielding, and the burst of 16 counts as one turn.
  "$nextrs" start "$project" --port "$nextrs_port" --pass-forwarded-headers --js-runtime embedded-v8 --isolates "$isolates" \
    --js-stall-timeout 10 --request-timeout 60 --metrics-addr "127.0.0.1:$og_metrics_port" >> "$out/nextrs-og.log" 2>&1 &
  nextrs_pid=$!
  pids+=($nextrs_pid)
  # Up to two minutes each: three servers start at once, each loading the
  # build.
  for port in "$next_port" "$nextrs_port" "$og_sharp_port"; do
    for _ in $(seq 1 480); do
      curl -sf --max-time 2 -o /dev/null "http://127.0.0.1:$port/api/health" && break
      sleep 0.25
    done
    curl -sf --max-time 2 -o /dev/null "http://127.0.0.1:$port/api/health" || { echo "server on $port did not start" >&2; tail -n 20 "$out"/*og*.log; exit 1; }
  done
  run og tests/compat/og.mjs --baseline "$baseline" --candidate "$candidate" --sharp "http://127.0.0.1:$og_sharp_port" \
    --metrics "http://127.0.0.1:$og_metrics_port/metrics.json" --spin-ms 15000 --project "$project" --json "$out/og.json"
  kill -TERM -- "-$og_sharp_pid" 2>/dev/null || kill -TERM "$og_sharp_pid" 2>/dev/null || true
  for _ in $(seq 1 80); do curl -s --max-time 2 -o /dev/null "http://127.0.0.1:$og_sharp_port/" || break; sleep 0.25; done
  if curl -s --max-time 2 -o /dev/null "http://127.0.0.1:$og_sharp_port/"; then kill -KILL -- "-$og_sharp_pid" 2>/dev/null || true; fi
  wait "$og_sharp_pid" 2>/dev/null || true
  stop_servers
fi

summary="$(node -e "const r=require('$out/compare.json');const c={};for(const x of r.results??r)c[x.verdict]=(c[x.verdict]??0)+1;console.log(JSON.stringify(c))" 2>/dev/null || echo '{}')"
echo "compare: $summary"
echo "{\"next\":\"$installed\",\"isolates\":$isolates,\"status\":$status,\"compare\":$summary}" > "$out/summary.json"
exit $status
