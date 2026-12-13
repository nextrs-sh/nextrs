#!/usr/bin/env bash
# Container memory scenarios for a NextRS binary: the heap and image
# budgets it chooses under a real cgroup memory limit, the refusals, the
# operator overrides, and survival under load where V8's own sizing would
# be OOM-killed.
#
#   scripts/container-memory-check.sh --binary target/release/nextrs --app fixtures/next-app \
#     [--cli docker|podman] [--image ubuntu:24.04] [--path /books/42] [--load-seconds 20] [--json OUT]
#
# The app is a project directory with an official `next build` output
# (.next). Each scenario starts the binary in a new container (the image
# needs glibc 2.35 or later) with --memory and an equal --memory-swap, and
# records pass/fail:
#
#   refused-256-4i       256 MiB, 4 isolates, no memory flags: exits 1 at start, naming
#                        the memory and --profile performance
#   default-256-1i       256 MiB, 1 isolate: ready; the heaps are budgeted from the
#                        container; image budgets 64 / 32 MiB (when the build has an
#                        image config)
#   load-512-4i          512 MiB, 4 isolates, no memory flags: ready, then concurrent load
#                        on --path for --load-seconds with no failed request, no OOM kill
#   performance-512-4i   --profile performance: V8's own sizing, with the start warning
#   explicit-256-4i      --js-heap-limit 64 where the default refuses: starts (the
#                        operator's override)
#   image-flags-256-1i   --image-memory-budget 300 --image-source-budget 100: used as given
#   unlimited-1i         no limit: V8's own sizing, image budgets 1024 / 512 MiB
#
# Needs bash, curl and the container CLI. Ports 39xx on 127.0.0.1.
set -uo pipefail
BIN="" APP="" CLI=docker IMAGE=ubuntu:24.04 LOAD_PATH=/ LOAD_SECONDS=20 JSON=""
while [[ $# -gt 0 ]]; do
  case "$1" in
    --binary) BIN="$2"; shift 2 ;;
    --app) APP="$2"; shift 2 ;;
    --cli) CLI="$2"; shift 2 ;;
    --image) IMAGE="$2"; shift 2 ;;
    --path) LOAD_PATH="$2"; shift 2 ;;
    --load-seconds) LOAD_SECONDS="$2"; shift 2 ;;
    --json) JSON="$2"; shift 2 ;;
    *) echo "unknown argument $1" >&2; exit 2 ;;
  esac
done
[[ -x $BIN && -d $APP/.next ]] || { echo "usage: $0 --binary FILE --app DIR(with .next)" >&2; exit 2; }
BIN=$(cd "$(dirname "$BIN")" && pwd)/$(basename "$BIN")
APP=$(cd "$APP" && pwd)
MIB=$((1024 * 1024))
PORT=3971 METRICS=3972
results=() failed=0 name=""
record() { # scenario pass|fail detail
  results+=("$1	$2	$3")
  printf '%-20s %s  %s\n' "$1" "$2" "$3"
  [[ $2 == pass ]] || failed=1
}
http() { curl -s -o /dev/null -w '%{http_code}' --max-time 5 "$1" 2>/dev/null || echo 000; }
metric() { curl -s --max-time 5 "http://127.0.0.1:$METRICS/metrics" | awk -v n="$1" '$1 == n { print $2; exit }'; }
stop() { [[ -n $name ]] && "$CLI" rm -f "$name" >/dev/null 2>&1; name=""; }
trap stop EXIT
# run SCENARIO MEMORY(MiB or "") ISOLATES [nextrs start flags...]: starts the container
run() {
  local scenario=$1 memory=$2 isolates=$3
  shift 3
  stop
  name="nextrs-memcheck-$scenario-$$"
  local limit=()
  [[ -n $memory ]] && limit=(--memory "${memory}m" --memory-swap "${memory}m")
  "$CLI" run -d --name "$name" "${limit[@]}" \
    -v "$BIN:/usr/local/bin/nextrs:ro" -v "$APP:/app:ro" \
    -p "127.0.0.1:$PORT:3000" -p "127.0.0.1:$METRICS:3001" \
    "$IMAGE" nextrs start /app --host 0.0.0.0 --port 3000 --metrics-addr 0.0.0.0:3001 \
    --js-runtime embedded-v8 --cache-dir /tmp/nextrs-cache --isolates "$isolates" "$@" >/dev/null
}
# ready: 0 when /readyz answers 200 within 60 s, 1 if the container exits or times out
ready() {
  for _ in $(seq 1 120); do
    [[ $(http "http://127.0.0.1:$METRICS/readyz") == 200 ]] && return 0
    [[ $("$CLI" inspect -f '{{.State.Running}}' "$name" 2>/dev/null) == true ]] || return 1
    sleep 0.5
  done
  return 1
}
logs() { "$CLI" logs "$name" 2>&1; }
exit_code() {
  for _ in $(seq 1 60); do
    [[ $("$CLI" inspect -f '{{.State.Running}}' "$name" 2>/dev/null) == true ]] || break
    sleep 0.5
  done
  "$CLI" inspect -f '{{.State.ExitCode}}' "$name" 2>/dev/null
}
oom_killed() { "$CLI" inspect -f '{{.State.OOMKilled}}' "$name" 2>/dev/null; }
# image_budgets EXPECT_MEMORY_MIB EXPECT_SOURCE_MIB: "" when they match or the build has no
# image config, else a description
image_budgets() {
  local memory source
  memory=$(metric nextrs_image_memory_budget_bytes)
  source=$(metric nextrs_image_source_budget_bytes)
  if [[ -z $memory ]]; then
    echo "skip:no image config"
  elif [[ $memory == $(($1 * MIB)) && $source == $(($2 * MIB)) ]]; then
    echo "ok:$(($memory / MIB))/$(($source / MIB)) MiB"
  else
    echo "bad:image budgets $(($memory / MIB))/$((${source:-0} / MIB)) MiB, expected $1/$2"
  fi
}

"$CLI" pull -q "$IMAGE" >/dev/null 2>&1 || true

# 1. Refused: 4 isolates cannot fit in 256 MiB beside the reserve.
run refused-256-4i 256 4
code=$(exit_code)
log=$(logs)
if [[ $code == 1 ]] && grep -q "cannot hold" <<<"$log" && grep -q -- "--profile performance" <<<"$log"; then
  record refused-256-4i pass "exit 1, names the memory and --profile performance"
else
  record refused-256-4i fail "exit=$code; log: $(tail -c 400 <<<"$log" | tr '\n' ' ')"
fi

# 2. Default under 256 MiB, 1 isolate.
run default-256-1i 256 1
if ready; then
  log=$(logs)
  img=$(image_budgets 64 32)
  if grep -q "V8 heaps budgeted" <<<"$log" && [[ $img != bad:* ]]; then
    record default-256-1i pass "heaps budgeted from the container; images ${img#*:}"
  else
    record default-256-1i fail "budget log: $(grep -c 'V8 heaps budgeted' <<<"$log"); images ${img#*:}"
  fi
else
  record default-256-1i fail "not ready; log: $(logs | tail -c 400 | tr '\n' ' ')"
fi

# 3. Load at 512 MiB with 4 isolates (V8's own sizing is OOM-killed here).
run load-512-4i 512 4
if ready; then
  end=$((SECONDS + LOAD_SECONDS)) ok=0 bad=0
  tmp=$(mktemp -d)
  for worker in $(seq 1 16); do
    (
      o=0 b=0
      while ((SECONDS < end)); do
        s=$(http "http://127.0.0.1:$PORT$LOAD_PATH")
        if [[ $s == 200 ]]; then o=$((o + 1)); else b=$((b + 1)); fi
      done
      echo "$o $b" >"$tmp/$worker"
    ) &
  done
  wait
  for f in "$tmp"/*; do read -r o b <"$f"; ok=$((ok + o)); bad=$((bad + b)); done
  rm -rf "$tmp"
  running=$("$CLI" inspect -f '{{.State.Running}}' "$name" 2>/dev/null)
  oom=$(oom_killed)
  if [[ $running == true && $oom != true && $bad == 0 && $ok -gt 0 ]]; then
    record load-512-4i pass "$ok requests 200, 0 failed, running, not OOM-killed"
  else
    record load-512-4i fail "ok=$ok failed=$bad running=$running oom_killed=$oom"
  fi
else
  record load-512-4i fail "not ready; log: $(logs | tail -c 400 | tr '\n' ' ')"
fi

# 4. --profile performance: the override keeps V8's sizing and warns.
run performance-512-4i 512 4 --profile performance
if ready; then
  sleep 1
  log=$(logs)
  if grep -q "V8 sizes each isolate's heap from the machine's memory" <<<"$log" && ! grep -q "V8 heaps budgeted" <<<"$log"; then
    record performance-512-4i pass "V8's own sizing, warned"
  else
    record performance-512-4i fail "warning: $(grep -c "V8 sizes each isolate" <<<"$log"); budgeted: $(grep -c 'V8 heaps budgeted' <<<"$log")"
  fi
else
  record performance-512-4i fail "not ready; log: $(logs | tail -c 400 | tr '\n' ' ')"
fi

# 5. An explicit heap limit is the operator's override: no refusal.
run explicit-256-4i 256 4 --js-heap-limit 64
if ready; then
  record explicit-256-4i pass "started with --js-heap-limit 64 where the default refuses"
else
  record explicit-256-4i fail "not ready; log: $(logs | tail -c 400 | tr '\n' ' ')"
fi

# 6. Explicit image budgets are used as given.
run image-flags-256-1i 256 1 --image-memory-budget 300 --image-source-budget 100
if ready; then
  img=$(image_budgets 300 100)
  if [[ $img != bad:* ]]; then
    record image-flags-256-1i pass "images ${img#*:}"
  else
    record image-flags-256-1i fail "${img#*:}"
  fi
else
  record image-flags-256-1i fail "not ready; log: $(logs | tail -c 400 | tr '\n' ' ')"
fi

# 7. No limit: unchanged.
run unlimited-1i "" 1
if ready; then
  log=$(logs)
  img=$(image_budgets 1024 512)
  if ! grep -q "V8 heaps budgeted" <<<"$log" && [[ $img != bad:* ]]; then
    record unlimited-1i pass "V8's own sizing; images ${img#*:}"
  else
    record unlimited-1i fail "budgeted: $(grep -c 'V8 heaps budgeted' <<<"$log"); images ${img#*:}"
  fi
else
  record unlimited-1i fail "not ready; log: $(logs | tail -c 400 | tr '\n' ' ')"
fi
stop

if [[ -n $JSON ]]; then
  {
    printf '{"binary_sha256":"%s","image":"%s","scenarios":[' "$(sha256sum "$BIN" | cut -d' ' -f1)" "$IMAGE"
    sep=""
    for r in "${results[@]}"; do
      IFS=$'\t' read -r scenario status detail <<<"$r"
      detail=${detail//\\/\\\\}; detail=${detail//\"/\\\"}
      printf '%s{"name":"%s","status":"%s","detail":"%s"}' "$sep" "$scenario" "$status" "$detail"
      sep=","
    done
    printf ']}\n'
  } >"$JSON"
fi
exit $failed
