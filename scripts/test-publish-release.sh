#!/usr/bin/env bash
# Tests for scripts/publish-release.sh: the prerelease/stable channel, the
# publish commands (GitHub release flags, npm dist-tag, provenance) and the
# artifact checks that run before them. Uses fake artifacts and fake `gh`
# and `npm` that fail if called, so nothing is published. Run by
# release.yml.
set -euo pipefail
cd "$(dirname "$0")/.."
script=scripts/publish-release.sh

tmp=$(mktemp -d)
# A fixture pin: the tests must not depend on the real pin.env's state.
export V8_PIN_FILE="$tmp/pin.env"
printf 'ARCHIVE_SHA256=%064d\n' 7 >"$V8_PIN_FILE"
trap 'rm -rf "$tmp"' EXIT
mkdir -p "$tmp/bin"
for tool in gh npm; do
  printf '#!/bin/sh\necho "%s $*" >> "%s/called"\nexit 1\n' "$tool" "$tmp" > "$tmp/bin/$tool"
  chmod +x "$tmp/bin/$tool"
done
# macOS has shasum, not sha256sum.
if ! command -v sha256sum >/dev/null; then
  printf '#!/bin/sh\nexec shasum -a 256 "$@"\n' > "$tmp/bin/sha256sum"
  chmod +x "$tmp/bin/sha256sum"
fi
export PATH="$tmp/bin:$PATH"

fails=0 passes=0
ok() { passes=$((passes + 1)); echo "ok    $1"; }
bad() { fails=$((fails + 1)); echo "FAIL  $1"; [[ -z ${2:-} ]] || printf '%s\n' "$2" | sed 's/^/      /'; }

# expect_out NAME EXPECTED CMD...: CMD succeeds and prints EXPECTED exactly.
expect_out() {
  local name=$1 want=$2 got; shift 2
  if got=$("$@" 2>&1) && [[ $got == "$want" ]]; then ok "$name"; else bad "$name" "$got"; fi
}
# expect_fail NAME PATTERN CMD...: CMD fails with a message matching PATTERN.
expect_fail() {
  local name=$1 pat=$2 got; shift 2
  if got=$("$@" 2>&1); then bad "$name (succeeded)" "$got"
  elif [[ $got == *"$pat"* ]]; then ok "$name"
  else bad "$name (wrong error)" "$got"; fi
}
# expect_has NAME OUTPUT WORD...: OUTPUT contains every WORD.
expect_has() {
  local name=$1 out=$2 w; shift 2
  for w in "$@"; do [[ $out == *"$w"* ]] || { bad "$name: missing '$w'" "$out"; return; }; done
  ok "$name"
}
expect_lacks() {
  local name=$1 out=$2 w; shift 2
  for w in "$@"; do [[ $out != *"$w"* ]] || { bad "$name: has '$w'" "$out"; return; }; done
  ok "$name"
}

# --- channel -----------------------------------------------------------
for v in 0.1.0 1.0.0 10.20.30; do
  expect_out "channel $v is stable" $'npm_tag=latest\nprerelease=false' "$script" channel "$v"
done
for v in 0.1.0-rc.3 0.2.0-rc.1 1.0.0-beta.2 1.0.0-alpha.0 0.1.0-rc.10; do
  expect_out "channel $v is a prerelease" $'npm_tag=next\nprerelease=true' "$script" channel "$v"
done
for v in v0.1.0 0.1 0.1.0-rc 0.1.0-RC.1 0.1.0-rc.3+build 0.1.0-pre.1 0.1.0-rc.1.2 "0.1.0 " " 0.1.0" 0.1.0-rc.x; do
  expect_fail "channel '$v' is refused" "not a release version" "$script" channel "$v"
done
expect_fail "empty version is refused" "usage" "$script" channel ""

# --- fake artifacts ------------------------------------------------------
# make_dist DIR VERSION [PRERELEASE] [DIST_TAG]: what the build job uploads.
make_dist() {
  local d=$1 v=$2 pre=${3:-} tag=${4:-} a
  [[ -n $pre ]] || { [[ $v == *-* ]] && pre=true || pre=false; }
  [[ -n $tag ]] || { [[ $v == *-* ]] && tag=next || tag=latest; }
  mkdir -p "$d/npm"
  a="nextrs-v$v-linux-x86_64"
  echo "archive $v" > "$d/$a.tar.gz"
  (cd "$d" && sha256sum "$a.tar.gz" > "$a.tar.gz.sha256")
  local asha; asha=$(cut -d' ' -f1 "$d/$a.tar.gz.sha256")
  local v8; v8=$(sed -n 's/^ARCHIVE_SHA256=//p' "$V8_PIN_FILE")
  printf '{"version":"%s","prerelease":%s,"archive_sha256":"%s","v8_library_sha256":"%s"}\n' "$v" "$pre" "$asha" "$v8" > "$d/$a.manifest.json"
  echo "tarball $v" > "$d/npm/nextrs-cli-$v.tgz"
  (cd "$d/npm" && sha256sum "nextrs-cli-$v.tgz" > "nextrs-cli-$v.tgz.sha256")
  local tsha; tsha=$(cut -d' ' -f1 "$d/npm/nextrs-cli-$v.tgz.sha256")
  printf '{"version":"%s","dist_tag":"%s","tarball_sha256":"%s","archive_sha256":"%s","integrity":"sha512-%s"}\n' "$v" "$tag" "$tsha" "$asha" "$tsha" > "$d/npm/nextrs-cli-$v.npm.json"
}

# --- publish commands (dry run) -------------------------------------------
# 0.1.0-rc.2 has committed release notes; 9.9.9 and 9.9.9-beta.1 do not.
for v in 0.1.0-rc.2 9.9.9-beta.1 9.9.9; do
  d="$tmp/dist-$v"; make_dist "$d" "$v"
  gh_out=$("$script" github "$v" --dist "$d" --dry-run 2>&1) || bad "github $v --dry-run" "$gh_out"
  npm_out=$("$script" npm "$v" --dist "$d" --dry-run 2>&1) || bad "npm $v --dry-run" "$npm_out"
  expect_has "github $v: tag, title, assets" "$gh_out" "dry-run: gh release create v$v --verify-tag" "--title NextRS\\ v$v" \
    "$d/nextrs-v$v-linux-x86_64.tar.gz " "$d/nextrs-v$v-linux-x86_64.tar.gz.sha256 " "$d/nextrs-v$v-linux-x86_64.manifest.json"
  expect_has "npm $v: provenance, public" "$npm_out" "dry-run: npm publish $d/npm/nextrs-cli-$v.tgz " "--access public" "--provenance"
  if [[ $v == *-* ]]; then
    expect_has "github $v is a prerelease, not latest" "$gh_out" "--prerelease --latest=false"
    expect_has "npm $v goes to next" "$npm_out" "--tag next "
    expect_lacks "npm $v never names latest" "$npm_out" "latest"
  else
    expect_has "github $v is the latest release" "$gh_out" "--latest "
    expect_lacks "github $v is not a prerelease" "$gh_out" "--prerelease" "--latest=false"
    expect_has "npm $v goes to latest" "$npm_out" "--tag latest "
  fi
  if [[ -f release/v$v-release-notes.md ]]; then
    expect_has "github $v uses its release notes" "$gh_out" "--notes-file release/v$v-release-notes.md"
  else
    expect_has "github $v generates notes" "$gh_out" "--generate-notes"
  fi
done

# A relative --dist gets "./" so npm reads a file, not a GitHub repository.
rel="dist-rel-test-$$"; make_dist "$rel" 9.9.9-rc.1
trap 'rm -rf "$tmp" "$rel"' EXIT
npm_out=$("$script" npm 9.9.9-rc.1 --dist "$rel" --dry-run 2>&1) || true
expect_has "relative tarball path starts with ./" "$npm_out" "npm publish ./$rel/npm/nextrs-cli-9.9.9-rc.1.tgz"
rm -rf "$rel"

# --- artifact checks -----------------------------------------------------
v=0.1.0-rc.3
fresh() { rm -rf "$tmp/d"; make_dist "$tmp/d" "$@"; }

fresh "$v"; expect_out "verify passes on good artifacts" "verified: v$v (prerelease, npm next)" "$script" verify "$v" --dist "$tmp/d"
fresh 1.0.0; expect_out "verify reports a stable channel" "verified: v1.0.0 (stable, npm latest)" "$script" verify 1.0.0 --dist "$tmp/d"

fresh "$v"; echo tampered >> "$tmp/d/nextrs-v$v-linux-x86_64.tar.gz"
expect_fail "changed archive is refused" "does not match its .sha256" "$script" npm "$v" --dist "$tmp/d" --dry-run
fresh "$v"; echo tampered >> "$tmp/d/npm/nextrs-cli-$v.tgz"
expect_fail "changed npm tarball is refused" "does not match its .sha256" "$script" npm "$v" --dist "$tmp/d" --dry-run
fresh "$v"; rm "$tmp/d/npm/nextrs-cli-$v.tgz.sha256"
expect_fail "missing tarball checksum is refused" "missing" "$script" github "$v" --dist "$tmp/d" --dry-run
fresh "$v" true latest
expect_fail "prerelease packed for latest is refused" "dist_tag is latest, $v needs next" "$script" npm "$v" --dist "$tmp/d" --dry-run
fresh 1.0.0 false next
expect_fail "stable packed for next is refused" "dist_tag is next, 1.0.0 needs latest" "$script" npm 1.0.0 --dist "$tmp/d" --dry-run
fresh "$v" false
expect_fail "manifest calling a prerelease stable is refused" "prerelease is false" "$script" github "$v" --dist "$tmp/d" --dry-run
rm -rf "$tmp/d"; make_dist "$tmp/d" 0.1.0-rc.2; mv "$tmp/d/nextrs-v0.1.0-rc.2-linux-x86_64.tar.gz" "$tmp/d/nextrs-v$v-linux-x86_64.tar.gz"
expect_fail "artifacts of another version are refused" "missing" "$script" verify "$v" --dist "$tmp/d"
fresh "$v"; other=$(printf '%064d' 0)
node -e 'const f=process.argv[1], j=JSON.parse(require("fs").readFileSync(f,"utf8")); j.archive_sha256=process.argv[2]; require("fs").writeFileSync(f, JSON.stringify(j))' "$tmp/d/npm/nextrs-cli-$v.npm.json" "$other"
expect_fail "tarball packed from another archive is refused" "not packed from this archive" "$script" npm "$v" --dist "$tmp/d" --dry-run
fresh "$v"; node -e 'const f=process.argv[1], j=JSON.parse(require("fs").readFileSync(f,"utf8")); j.v8_library_sha256=null; require("fs").writeFileSync(f, JSON.stringify(j))' "$tmp/d/nextrs-v$v-linux-x86_64.manifest.json"
expect_fail "a binary without the pinned V8 library is refused" "not the pinned V8 library" "$script" verify "$v" --dist "$tmp/d"
fresh "$v"; node -e 'const f=process.argv[1], j=JSON.parse(require("fs").readFileSync(f,"utf8")); j.v8_library_sha256=process.argv[2]; require("fs").writeFileSync(f, JSON.stringify(j))' "$tmp/d/nextrs-v$v-linux-x86_64.manifest.json" "$(printf '%064d' 1)"
expect_fail "a binary linked with another V8 library is refused" "not the pinned V8 library" "$script" npm "$v" --dist "$tmp/d" --dry-run
fresh "$v"; node -e 'const f=process.argv[1], j=JSON.parse(require("fs").readFileSync(f,"utf8")); delete j.integrity; require("fs").writeFileSync(f, JSON.stringify(j))' "$tmp/d/npm/nextrs-cli-$v.npm.json"
expect_fail "npm metadata without integrity is refused" "no sha512 integrity" "$script" npm "$v" --dist "$tmp/d" --dry-run
fresh "$v"
good_archive=$(sha256sum "$tmp/d/nextrs-v$v-linux-x86_64.tar.gz" | cut -d' ' -f1)
good_tarball=$(sha256sum "$tmp/d/npm/nextrs-cli-$v.tgz" | cut -d' ' -f1)
expect_out "the build job's hashes are accepted" "verified: v$v (prerelease, npm next)" env EXPECT_ARCHIVE_SHA256="$good_archive" EXPECT_TARBALL_SHA256="$good_tarball" "$script" verify "$v" --dist "$tmp/d"
expect_fail "an archive other than the build job's is refused" "not the archive the build job made" env EXPECT_ARCHIVE_SHA256="$(printf '0%.0s' $(seq 64))" "$script" verify "$v" --dist "$tmp/d"
expect_fail "a tarball other than the build job's is refused" "not the tarball the build job made" env EXPECT_TARBALL_SHA256="$(printf '0%.0s' $(seq 64))" "$script" verify "$v" --dist "$tmp/d"
expect_fail "unknown command is refused" "unknown command" "$script" release "$v"
expect_fail "unknown option is refused" "unknown option" "$script" npm "$v" --tag latest

# Nothing above may have run gh or npm.
if [[ -s $tmp/called ]]; then bad "dry runs never call gh or npm" "$(cat "$tmp/called")"; else ok "dry runs never call gh or npm"; fi

# --- npm dist-tag read-back after a publish (fake npm) --------------------
# A fake npm whose `publish` succeeds and whose registry shows the new
# version only from the SHOW_AFTER-th read of the dist-tag, as when the
# registry takes minutes to show a release. Nothing reaches the registry.
mkdir -p "$tmp/pub/bin"
cat > "$tmp/pub/bin/npm" <<'EOF'
#!/bin/sh
state=${FAKE_NPM_STATE:?}
case "$1" in
  publish) echo "publish $*" >> "$state.log"; exit 0 ;;
  view)
    case "$3" in
      dist-tags.latest) echo "${FAKE_LATEST:-9.9.8}" ;;
      dist-tags.*)
        n=$(($(cat "$state.reads" 2>/dev/null || echo 0) + 1)); echo "$n" > "$state.reads"
        if [ "$n" -ge "${SHOW_AFTER:-1}" ]; then echo "$FAKE_NEW"; else echo "$FAKE_OLD"; fi ;;
      dist.integrity) echo "${FAKE_INTEGRITY-$(node -p 'JSON.parse(require("fs").readFileSync(process.env.FAKE_NPM_JSON,"utf8")).integrity')}" ;;
      *) echo "{ next: '...' }" ;;
    esac ;;
  *) exit 1 ;;
esac
EOF
chmod +x "$tmp/pub/bin/npm"
# pub_npm NAME SHOW_AFTER WAIT POLL: publish 9.9.9-rc.1 with that registry delay.
pub_npm() {
  rm -f "$tmp/pub/state".*; rm -rf "$tmp/pubd"; make_dist "$tmp/pubd" 9.9.9-rc.1
  PATH="$tmp/pub/bin:$PATH" FAKE_NPM_STATE="$tmp/pub/state" FAKE_OLD=9.9.9-rc.0 FAKE_NEW=9.9.9-rc.1 FAKE_NPM_JSON="$tmp/pubd/npm/nextrs-cli-9.9.9-rc.1.npm.json" \
    SHOW_AFTER=$2 NPM_TAG_WAIT=$3 NPM_TAG_POLL=$4 "$script" npm 9.9.9-rc.1 --dist "$tmp/pubd"
}
# Shown at the 8th read: past the six reads the script used to make (0.1.0-rc.3).
out=$(pub_npm late 8 20 1 2>&1) && expect_has "dist-tag read-back waits for a slow registry" "$out" "npm dist-tag next is 9.9.9-rc.1 (after 7s)" \
  || bad "dist-tag read-back waits for a slow registry" "$out"
expect_has "the publish ran once, to next" "$(cat "$tmp/pub/state.log")" "publish" "--tag next" "--provenance"
expect_fail "a registry that never shows the version fails with what to check" "The publish itself may have succeeded" pub_npm never 99 2 1
expect_fail "a zero poll interval is refused" "NPM_TAG_POLL at least 1" pub_npm bad 1 10 0
out=$(pub_npm ok 1 5 1 2>&1) && expect_has "the published tarball's integrity and latest are checked" "$out" "integrity matches the verified tarball" "latest is 9.9.8 (unchanged" \
  || bad "the published tarball's integrity and latest are checked" "$out"
expect_fail "a registry tarball other than the verified one fails" "registry integrity is 'sha512-other'" env FAKE_INTEGRITY=sha512-other bash -c "$(declare -f pub_npm make_dist); tmp='$tmp' script='$script'; pub_npm wrong 1 5 1"
expect_fail "a missing version (no integrity) fails" "registry integrity is ''" env FAKE_INTEGRITY= bash -c "$(declare -f pub_npm make_dist); tmp='$tmp' script='$script'; pub_npm missing 1 5 1"
expect_fail "a prerelease that became latest fails" "a prerelease must never be latest" env FAKE_LATEST=9.9.9-rc.1 bash -c "$(declare -f pub_npm make_dist); tmp='$tmp' script='$script'; pub_npm latest 1 5 1"

echo "$passes passed, $fails failed"
[[ $fails == 0 ]]
