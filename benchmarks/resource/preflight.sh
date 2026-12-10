#!/usr/bin/env bash
# Native Linux preflight for the resource benchmarks. Read-only: it reads /proc, /sys and
# `docker|podman info`/`image inspect`, and changes nothing on the host (--record writes one
# file). One line per check,
# PASS / WARN / FAIL; exits 1 if any check fails.
#
#   OUT=/abs/results/linux-YYYYMMDD benchmarks/resource/preflight.sh [--container-check] [--images LIST]
#
#   --container-check  also start ONE throwaway container (alpine, --rm, --network none) to read
#                      its memory.max under --memory 256m: Docker pulls alpine if it is
#                      missing and removes the container; nothing on the host changes. Off by
#                      default because it runs a container.
#   --images LIST      comma-separated images that must be present (default: the Series 1
#                      images, nextrs-s1:{rc3,re23,re4} and the fault-app images).
#   --bins LIST        comma-separated files that must exist and be executable (default:
#                      $OUT/nextrs-rc3, $OUT/nextrs-re23, $OUT/nextrs-re4, $OUT/nextrs-loadgen).
#   --max-load N       highest 1-minute load average to pass (default 0.5).
#   --min-free-gib N   free disk under $OUT (default 20).
#   --min-avail-gib N  MemAvailable to pass (default 8).
#   --min-cores N      physical cores (distinct package/core pairs) to pass (default 0: not checked).
#   --min-mem-gib N    MemTotal in GiB to pass (default 0: not checked). A machine with 16 GiB
#                      installed reports about 15.5 GiB: pass 15 for a 16 GiB floor.
#   --max-io-psi N     highest I/O pressure, `some` avg60 in percent (default 1.0; `full` must be
#                      below a tenth of it). CPU pressure must stay below the same bound.
#   --allow-rotational a rotational disk under $OUT is a WARN, not a FAIL (diagnostic runs only).
#   --engine E         container engine: docker (default) or podman (labelled in every line).
#   --record FILE      also write the host's identity and limits as JSON to FILE (kernel, CPU,
#                      SMT, frequency boost, memory, swap, THP, disk, engine, cgroup, limits).
#
# Environment: OUT (required, absolute), NODE (the node binary the harness will use; default
# `node`), NODE_PIN (default 24.18.0).
set -uo pipefail

CONTAINER=0
IMAGES="velasia-node:s1,velasia-nextrs:s1,velasia-api:s1,nextrs-s1:rc3,nextrs-s1:re23,nextrs-s1:re4"
IMAGES="$IMAGES,nextrs-fault:node,nextrs-fault:rc3,nextrs-fault:re23,nextrs-fault:re4"
BINS=""
MAX_LOAD=0.5
MIN_FREE=20
MIN_AVAIL=8
MIN_CORES=0
MIN_MEM=0
MAX_IO_PSI=1.0
ROTATIONAL=fail
ENGINE=docker
RECORD=""
while [ $# -gt 0 ]; do
  case "$1" in
    --container-check) CONTAINER=1 ;;
    --images) IMAGES=$2; shift ;;
    --bins) BINS=$2; shift ;;
    --max-load) MAX_LOAD=$2; shift ;;
    --min-free-gib) MIN_FREE=$2; shift ;;
    --min-avail-gib) MIN_AVAIL=$2; shift ;;
    --min-cores) MIN_CORES=$2; shift ;;
    --min-mem-gib) MIN_MEM=$2; shift ;;
    --max-io-psi) MAX_IO_PSI=$2; shift ;;
    --allow-rotational) ROTATIONAL=warn ;;
    --engine) ENGINE=$2; shift ;;
    --record) RECORD=$2; shift ;;
    *) echo "unknown option $1" >&2; exit 2 ;;
  esac
  shift
done
case "$ENGINE" in docker | podman) ;; *) echo "--engine must be docker or podman" >&2; exit 2 ;; esac
NODE=${NODE:-node}
NODE_PIN=${NODE_PIN:-24.18.0}

fails=0
warns=0
pass() { printf 'PASS  %-18s %s\n' "$1" "$2"; }
warn() { printf 'WARN  %-18s %s\n' "$1" "$2"; warns=$((warns + 1)); }
fail() { printf 'FAIL  %-18s %s\n' "$1" "$2"; fails=$((fails + 1)); }
have() { command -v "$1" >/dev/null 2>&1; }

# OUT: absolute, so it survives every cd in the runbook.
if [ -z "${OUT:-}" ]; then fail out "OUT is not set"
else
  case "$OUT" in
    /*) pass out "$OUT" ;;
    *) fail out "OUT=$OUT is not absolute" ;;
  esac
fi
[ -n "$BINS" ] || BINS="${OUT:-/missing}/nextrs-rc3,${OUT:-/missing}/nextrs-re23,${OUT:-/missing}/nextrs-re4,${OUT:-/missing}/nextrs-loadgen"

# Kernel and cgroups (the host's own view).
fs=$(stat -fc %T /sys/fs/cgroup 2>/dev/null || echo unreadable)
[ "$fs" = cgroup2fs ] && pass cgroupfs "/sys/fs/cgroup is cgroup2fs" || fail cgroupfs "/sys/fs/cgroup is $fs (need cgroup v2)"
ctrl=$(cat /sys/fs/cgroup/cgroup.controllers 2>/dev/null || echo "")
missing=""
for c in cpu cpuset memory io pids; do case " $ctrl " in *" $c "*) ;; *) missing="$missing $c" ;; esac; done
[ -z "$ctrl" ] && fail controllers "cannot read /sys/fs/cgroup/cgroup.controllers" \
  || { [ -z "$missing" ] && pass controllers "$ctrl" || fail controllers "missing:$missing (have: $ctrl)"; }
psi=$(sed -n 's/^some avg10=\([0-9.]*\) avg60=\([0-9.]*\).*/\2/p' /proc/pressure/memory 2>/dev/null)
if [ -z "$psi" ]; then fail psi-memory "/proc/pressure/memory unreadable (PSI off?)"
elif awk -v v="$psi" 'BEGIN { exit !(v == 0) }'; then pass psi-memory "memory some avg60=$psi"
else fail psi-memory "memory some avg60=$psi (must be 0.00)"; fi
# I/O and CPU pressure: storage or CPU contention from anything else on the host (a busy or
# rotational disk stalls databases and page-cache refills; other work steals CPU).
psi_avg60() { sed -n "s/^$2 avg10=[0-9.]* avg60=\([0-9.]*\).*/\1/p" "/proc/pressure/$1" 2>/dev/null; }
io_some=$(psi_avg60 io some); io_full=$(psi_avg60 io full)
if [ -z "$io_some" ]; then fail psi-io "/proc/pressure/io unreadable"
elif awk -v s="$io_some" -v f="${io_full:-0}" -v m="$MAX_IO_PSI" 'BEGIN { exit !(s < m && f < m / 10) }'; then
  pass psi-io "io some avg60=$io_some full avg60=${io_full:-?}"
else fail psi-io "io some avg60=$io_some full avg60=${io_full:-?} (need some < $MAX_IO_PSI, full < $MAX_IO_PSI/10)"; fi
cpu_some=$(psi_avg60 cpu some)
if [ -z "$cpu_some" ]; then warn psi-cpu "/proc/pressure/cpu unreadable"
elif awk -v s="$cpu_some" -v m="$MAX_IO_PSI" 'BEGIN { exit !(s < m) }'; then pass psi-cpu "cpu some avg60=$cpu_some"
else fail psi-cpu "cpu some avg60=$cpu_some (need < $MAX_IO_PSI)"; fi
avail_gib=$(awk '/^MemAvailable/ { printf "%.1f", $2 / 1048576 }' /proc/meminfo 2>/dev/null)
awk -v a="${avail_gib:-0}" -v m="$MIN_AVAIL" 'BEGIN { exit !(a >= m) }' && pass memory "MemAvailable ${avail_gib} GiB" \
  || fail memory "MemAvailable ${avail_gib:-?} GiB (need $MIN_AVAIL)"

# Host capacity: physical cores and installed memory. Off unless a floor is given. A core is a
# distinct set of SMT siblings (core_cpus_list, or thread_siblings_list on older kernels): core
# ids can repeat across dies of one package. Offline CPUs have no topology directory. Unreadable
# topology counts nothing (cores=0, recorded as 0).
cores=$(for c in /sys/devices/system/cpu/cpu[0-9]*/topology; do
  cat "$c/core_cpus_list" 2>/dev/null || cat "$c/thread_siblings_list" 2>/dev/null; done | sort -u | grep -c .)
total_gib=$(awk '/^MemTotal/ { printf "%.1f", $2 / 1048576 }' /proc/meminfo 2>/dev/null)
if [ "$MIN_CORES" != 0 ] || [ "$MIN_MEM" != 0 ]; then
  if [ "${cores:-0}" -ge "$MIN_CORES" ] && awk -v t="${total_gib:-0}" -v m="$MIN_MEM" 'BEGIN { exit !(t >= m) }'; then
    pass capacity "$cores physical cores, MemTotal ${total_gib} GiB"
  else fail capacity "$cores physical cores, MemTotal ${total_gib:-?} GiB (need >= $MIN_CORES cores, >= $MIN_MEM GiB)"; fi
fi

# Host contention.
load=$(cut -d' ' -f1 /proc/loadavg 2>/dev/null || echo 99)
awk -v l="$load" -v m="$MAX_LOAD" 'BEGIN { exit !(l < m) }' && pass load "1-min load $load (< $MAX_LOAD)" || fail load "1-min load $load (need < $MAX_LOAD after 5 min idle)"
govs=$(cat /sys/devices/system/cpu/cpu*/cpufreq/scaling_governor 2>/dev/null | sort | uniq -c | tr -s ' ' | tr '\n' ';')
if [ -z "$govs" ]; then warn governor "no cpufreq governors readable"
elif [ "$(cat /sys/devices/system/cpu/cpu*/cpufreq/scaling_governor | sort -u)" = performance ]; then pass governor "$govs"
else fail governor "$govs (need performance on every core)"; fi
swap_used=$(awk '/^SwapTotal/ { t = $2 } /^SwapFree/ { f = $2 } END { print t - f }' /proc/meminfo 2>/dev/null)
[ "${swap_used:-1}" = 0 ] && pass swap "no swap in use" || fail swap "$((${swap_used:-0} / 1024)) MiB of swap in use (clear or disable it and record that)"
if [ -n "${OUT:-}" ]; then
  dir=$OUT; while [ ! -d "$dir" ] && [ "$dir" != / ]; do dir=$(dirname "$dir"); done
  free_gib=$(df -Pk "$dir" 2>/dev/null | awk 'NR == 2 { printf "%d", $4 / 1048576 }')
  [ "${free_gib:-0}" -ge "$MIN_FREE" ] && pass disk "${free_gib} GiB free under $dir" || fail disk "${free_gib:-?} GiB free under $dir (need $MIN_FREE)"
  # The block device under OUT (through a partition, device mapper or btrfs): rotational?
  src=$(findmnt -no SOURCE --target "$dir" 2>/dev/null | sed 's/\[.*//' | head -1)
  rota=$(lsblk -sndo ROTA "$src" 2>/dev/null | tr -d ' ' | sort -u | tr '\n' ' ' | sed 's/ $//')
  disk_model=$(lsblk -sndo MODEL "$src" 2>/dev/null | sed '/^ *$/d' | tail -1 | sed 's/ *$//')
  case "$rota" in
    0) pass storage "$src non-rotational${disk_model:+ ($disk_model)}" ;;
    "") [ "$ROTATIONAL" = warn ] && warn storage "cannot tell whether $src is rotational (allowed: diagnostic only)" \
          || fail storage "cannot tell whether $src is rotational (ZFS, NFS, overlay?): check it by hand; --allow-rotational to proceed" ;;
    *) [ "$ROTATIONAL" = warn ] && warn storage "$src is rotational${disk_model:+ ($disk_model)} (allowed: diagnostic only)" \
         || fail storage "$src is rotational${disk_model:+ ($disk_model)} (need SSD/NVMe; --allow-rotational for diagnostic runs)" ;;
  esac
fi

# Container engine: native Docker Engine (never the Docker Desktop VM) or Podman, cgroup v2,
# systemd driver, every host CPU visible.
container_limits() {
  # memory.max under --memory 256m and cpu.max under --cpus 1, as one throwaway container sees
  # them: the limits a run's container gets must be visible inside it.
  "$ENGINE" run --rm --network none --memory 256m --memory-swap 256m --cpus 1 alpine \
    sh -c 'cat /sys/fs/cgroup/memory.max /sys/fs/cgroup/cpu.max' 2>/dev/null | tr '\n' '|'
}
if ! have "$ENGINE"; then
  fail "$ENGINE" "$ENGINE CLI not found"
elif [ "$ENGINE" = docker ]; then
  ctx=$(docker context show 2>/dev/null || echo "?")
  [ "$ctx" = desktop-linux ] && fail docker-context "context desktop-linux (Docker Desktop VM)" || pass docker-context "$ctx"
  info=$(docker info --format '{{.ServerVersion}}|{{.CgroupVersion}}|{{.CgroupDriver}}|{{.OperatingSystem}}|{{.NCPU}}|{{.MemTotal}}' 2>/dev/null)
  if [ -z "${info%%|*}" ]; then
    # No server version: no daemon answered (the template still prints its separators).
    fail docker-info "docker info failed (no daemon reachable)"
    info=""
  else
    IFS='|' read -r ver cgv drv os ncpu mem <<<"$info"
    engine_desc="docker $ver, $os"
    [ "$cgv" = 2 ] && pass docker-cgroup "cgroup v$cgv" || fail docker-cgroup "cgroup v$cgv (need 2)"
    [ "$drv" = systemd ] && pass docker-driver "$drv" || fail docker-driver "$drv (need systemd)"
    case "$os" in *"Docker Desktop"*) fail docker-engine "$os $ver (Docker Desktop)" ;; *) pass docker-engine "$os, engine $ver, $ncpu CPUs, $((mem / 1048576)) MiB" ;; esac
    [ "$ncpu" = "$(nproc)" ] && pass docker-cpus "$ncpu = host CPUs" || fail docker-cpus "docker sees $ncpu CPUs, the host $(nproc) (a VM in between?)"
  fi
else
  info=$(podman info --format '{{.Version.Version}}|{{.Host.CgroupsVersion}}|{{.Host.CgroupManager}}|{{.Host.CPUs}}|{{.Host.MemTotal}}|{{.Host.Security.Rootless}}|{{.Host.CgroupControllers}}' 2>/dev/null)
  if [ -z "$info" ]; then
    fail podman-info "podman info failed"
  else
    IFS='|' read -r ver cgv drv ncpu mem rootless ctl <<<"$info"
    engine_desc="podman $ver, rootless=$rootless"
    [ "$cgv" = v2 ] && pass podman-cgroup "cgroup $cgv" || fail podman-cgroup "cgroup $cgv (need v2)"
    [ "$drv" = systemd ] && pass podman-driver "$drv" || fail podman-driver "$drv (need systemd)"
    pass podman-engine "podman $ver, rootless=$rootless, $ncpu CPUs, $((mem / 1048576)) MiB"
    [ "$ncpu" = "$(nproc)" ] && pass podman-cpus "$ncpu = host CPUs" || fail podman-cpus "podman sees $ncpu CPUs, the host $(nproc) (a VM in between?)"
    # Rootless containers get only the controllers systemd delegates to the user.
    missing=""
    for c in cpu memory pids; do case " $ctl " in *" $c "* | *"[$c "* | *" $c]"* | *"[$c]"*) ;; *) missing="$missing $c" ;; esac; done
    [ -z "$missing" ] && pass podman-controllers "$ctl" || fail podman-controllers "missing:$missing (have: $ctl; delegate them to the user slice)"
  fi
fi
if have "$ENGINE" && [ -n "${info:-}" ]; then
  IFS=',' read -ra want <<<"$IMAGES"
  for i in "${want[@]}"; do
    id=$("$ENGINE" image inspect --format '{{.Id}}' "$i" 2>/dev/null) && pass image "$i ${id:0:19}" || fail image "$i not present"
  done
  if [ "$CONTAINER" = 1 ]; then
    seen=$(container_limits)
    [ "$seen" = "268435456|100000 100000|" ] && pass cgroup-limits "256m/1-CPU container sees memory.max 268435456, cpu.max 100000 100000" \
      || fail cgroup-limits "256m/1-CPU container sees '${seen:-nothing}' (need 268435456|100000 100000|)"
  else
    warn cgroup-limits "not checked (pass --container-check: starts one alpine container)"
  fi
fi

# Binaries and the harness's Node.js.
IFS=',' read -ra bins <<<"$BINS"
for b in "${bins[@]}"; do
  [ -f "$b" ] && [ -x "$b" ] && pass binary "$b" || fail binary "$b missing or not executable"
done
if have "$NODE" || [ -x "$NODE" ]; then
  nv=$("$NODE" --version 2>/dev/null | sed 's/^v//')
  [ "$nv" = "$NODE_PIN" ] && pass node "$NODE $nv" || warn node "$NODE is $nv, the pin is $NODE_PIN (record it)"
else
  fail node "$NODE not found (set NODE=/path/to/node $NODE_PIN)"
fi

# Host identity and limits, for the result directory (--record).
if [ -n "$RECORD" ]; then
  rd() { cat "$1" 2>/dev/null | head -1 | tr -d '\n"' ; }
  machine=$(sha256sum /etc/machine-id 2>/dev/null | cut -c1-16)
  boost=$(rd /sys/devices/system/cpu/cpufreq/boost)
  [ -n "$boost" ] || boost=$(rd /sys/devices/system/cpu/intel_pstate/no_turbo | sed 's/^0$/on/; s/^1$/off/')
  cat >"$RECORD" <<JSON
{
  "recorded": "$(date -u +%FT%TZ)",
  "machine_id_sha256_16": "$machine",
  "kernel": "$(uname -r)",
  "cpu_model": "$(sed -n 's/^model name[[:space:]]*: //p' /proc/cpuinfo | head -1)",
  "cpus_online": $(nproc --all),
  "cpus_available": $(nproc),
  "physical_cores": ${cores:-0},
  "smt": "$(rd /sys/devices/system/cpu/smt/control)",
  "frequency_boost": "$boost",
  "governors": "$(echo "$govs" | sed 's/^ //')",
  "mem_total_kib": $(awk '/^MemTotal/ { print $2 }' /proc/meminfo),
  "swap_total_kib": $(awk '/^SwapTotal/ { print $2 }' /proc/meminfo),
  "swap_used_kib": ${swap_used:-0},
  "thp": "$(rd /sys/kernel/mm/transparent_hugepage/enabled)",
  "out_device": "${src:-}",
  "out_rotational": "${rota:-}",
  "out_disk_model": "${disk_model:-}",
  "cgroup": "$(sed -n 's/^0:://p' /proc/self/cgroup)",
  "cgroup_controllers": "$ctrl",
  "engine": "${engine_desc:-none}",
  "nofile_limit": "$(ulimit -n)",
  "load1": "$load",
  "psi_memory_some_avg60": "${psi:-}",
  "psi_io_some_avg60": "${io_some:-}",
  "psi_io_full_avg60": "${io_full:-}",
  "psi_cpu_some_avg60": "${cpu_some:-}",
  "preflight_fails": $fails,
  "preflight_warns": $warns
}
JSON
  pass record "$RECORD"
fi

echo
echo "$fails fail, $warns warn"
[ "$fails" = 0 ]
