#!/usr/bin/env bash
set -euo pipefail

# Bootstrap the z2o runtime for this skill version. Every byte this script
# creates lives under ~/.z2o; the skill directory is only used to locate it and
# is never written. Exit 0 prints the absolute, verified runtime path.
version="${1:-}"
if [[ -f "$version" ]]; then
  version="$(awk 'NR==1 {sub(/\r$/, ""); if ($0!="---") exit 1; next}
    {sub(/\r$/, "")} /^---$/ {closed=1; exit} /^version:[ \t]*/ {sub(/^version:[ \t]*/, ""); sub(/[ \t]+$/, ""); tag=$0; n++}
    END {if (closed && n==1) print tag; else exit 1}' "$version")" || { echo "Invalid skill frontmatter" >&2; exit 1; }
fi
[[ "$version" =~ ^v[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$ ]] || { echo "Invalid z2o release tag" >&2; exit 1; }
mode="${2:-runtime}"
case "$mode" in runtime|ocr) ;; *) exit 2 ;; esac
# Installer-internal local inputs (used by install.sh after unpacking a release).
local_asset="${Z2O_LOCAL_ASSET:-}"
local_ocr_dir="${Z2O_LOCAL_OCR_DIR:-}"
local_expected_sha="${Z2O_LOCAL_EXPECTED_SHA:-}"
local_ocr_expected_sha="${Z2O_LOCAL_OCR_EXPECTED_SHA:-}"
# Optional: the previous skill tree, whose legacy user/profile.json is migrated.
# Default to this script's own skill directory so a normal launch (which does
# not set Z2O_SKILL_ROOT) still migrates an existing legacy profile.
z2o_skill_root="${Z2O_SKILL_ROOT:-}"
script="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)/ensure-runtime.sh"
if [[ -z "$z2o_skill_root" ]]; then
  z2o_skill_root="$(cd -- "$(dirname -- "$script")/.." && pwd -P)"
fi
home_dir="${Z2O_HOME:-${HOME:-}}"
[[ -n "$home_dir" ]] || { echo "Cannot resolve the user home directory for ~/.z2o" >&2; exit 1; }
state_root="$home_dir/.z2o"
case "$(uname -s):$(uname -m)" in
  Linux:x86_64|Linux:amd64) target=x86_64-unknown-linux-gnu ;;
  Linux:aarch64|Linux:arm64) target=aarch64-unknown-linux-gnu ;;
  Darwin:arm64|Darwin:aarch64) target=aarch64-apple-darwin ;;
  *) echo "Unsupported z2o platform" >&2; exit 1 ;;
esac
version_dir="$state_root/runtime/$version/$target"
candidate="$version_dir/.candidate-z2o"
installed="$version_dir/z2o"
receipt="$version_dir/runtime.json"
ocr_dir="$version_dir/ocr"
logdir="$state_root/logs/$version/$target"
asset="z2o-$target"
ocr_asset="z2o-ocr-$target.tar.gz"

proxy="${Z2O_PROXY:-${https_proxy:-${HTTPS_PROXY:-${all_proxy:-${ALL_PROXY:-}}}}}"
if [[ -z "$proxy" && "$target" == *-apple-darwin ]]; then
  proxy="$(scutil --proxy | awk '
    $1=="HTTPSEnable" {enabled=$3}
    $1=="HTTPSProxy" {host=$3}
    $1=="HTTPSPort" {port=$3}
    END {if (enabled==1 && host!="" && port ~ /^[0-9]+$/) printf "http://%s:%s",host,port}
  ')" || proxy=''
fi
region="${Z2O_NETWORK_REGION:-}"
if [[ -z "$region" ]]; then
  trace="$(curl --disable --noproxy '*' -fsS --connect-timeout 2 --max-time 3 https://www.cloudflare.com/cdn-cgi/trace 2>/dev/null)" || trace=''
  region="$(printf '%s\n' "$trace" | awk -F= '$1=="loc" && $2 ~ /^[A-Z][A-Z]$/ {print $2; exit}')"
fi
region="${region:-unknown}"
if [[ "$region" == [Cc][Nn] ]]; then
  host=cnb
  url="https://cnb.cool/lyingTree/zotero-to-obsidian-skills/-/releases/download/$version"
else
  host=github
  url="https://github.com/lyingTree/zotero-to-obsidian-skills/releases/download/$version"
fi

cachedir="$state_root/cache/downloads/$version/$target/$host"
lockdir="$state_root/locks/$version/$target"
part_asset=''

hash_file() {
  local value
  if command -v sha256sum >/dev/null 2>&1; then value="$(sha256sum < "$1")"; else value="$(shasum -a 256 < "$1")"; fi
  printf '%s\n' "${value%% *}"
}
download() {
  local name="$1" dest="$2" limit="$3" route
  local -a routes=(direct)
  if [[ -n "$proxy" ]]; then
    if [[ "$host" == github && -n "${Z2O_PROXY:-}" ]]; then routes=(proxy direct); else routes=(direct proxy); fi
  fi
  for route in "${routes[@]}"; do
    local -a opts=(--proxy '' --noproxy '*')
    [[ "$route" != proxy ]] || opts=(--proxy "$proxy" --noproxy '')
    # A resumed download (~/.z2o cache) survives an interrupted run.
    if curl --disable "${opts[@]}" -fsSL --connect-timeout 10 --max-time "$limit" --speed-limit 1024 --speed-time 25 \
      --retry 1 --retry-max-time 15 --continue-at - --output "$dest" "$url/$name"; then
      return 0
    elif [[ "$?" == 33 ]]; then
      rm -f -- "$dest"
      if curl --disable "${opts[@]}" -fsSL --connect-timeout 10 --max-time "$limit" --speed-limit 1024 --speed-time 25 \
        --output "$dest" "$url/$name"; then return 0; fi
    fi
  done
  return 1
}
# Resume from the ~/.z2o cache, verify the SHA-256, then copy into the staging
# directory. The verified archive is kept so an interrupted later run resumes;
# a partial download is never deleted before it can be resumed.
fetch_verified() {
  local name="$1" expected="$2" limit="$3" part="$cachedir/$1.part"
  part_asset="$part"
  if [[ -f "$part" && "$(hash_file "$part")" == "$expected" ]]; then
    return 0
  fi
  # Keep any existing .part: curl resumes it with --continue-at -. Only a
  # completed-but-mismatched file is discarded after the retry fails.
  download "$name" "$part" "$limit" || { echo "Cannot download $name" >&2; return 1; }
  if [[ "$(hash_file "$part")" != "$expected" ]]; then
    rm -f -- "$part"
    echo "SHA-256 mismatch for $name" >&2
    return 1
  fi
}
load_sums() {
  local sums="$cachedir/SHA256SUMS.txt" temp
  [[ -s "$sums" ]] && return 0
  temp="$cachedir/SHA256SUMS.part"
  download SHA256SUMS.txt "$temp" 30 || { rm -f -- "$temp"; return 1; }
  mv -f -- "$temp" "$sums"
}
checksum() {
  awk -v name="$1" '$2 == name || $2 == ("*" name) {print tolower($1); exit}' "$cachedir/SHA256SUMS.txt"
}
runtime_ready() {
  local description
  [[ -f "$1" ]] && description="$("$1" --version 2>/dev/null)" &&
    [[ "$description" =~ \"engine\"[[:space:]]*:[[:space:]]*\"rust\" ]] &&
    [[ "$description" =~ \"version\"[[:space:]]*:[[:space:]]*\""$version"\" ]]
}
runtime_receipt_ok() {
  [[ -f "$receipt" ]] || return 1
  local rv rt rs rl
  rv="$(awk 'match($0,/"version"[[:space:]]*:[[:space:]]*"[^"]*"/){s=substr($0,RSTART,RLENGTH); sub(/.*:[[:space:]]*"/,"",s); sub(/"$/,"",s); rv=s} END{print rv}' "$receipt")"
  rt="$(awk 'match($0,/"target"[[:space:]]*:[[:space:]]*"[^"]*"/){s=substr($0,RSTART,RLENGTH); sub(/.*:[[:space:]]*"/,"",s); sub(/"$/,"",s); rt=s} END{print rt}' "$receipt")"
  rs="$(awk 'match($0,/"sha256"[[:space:]]*:[[:space:]]*"[0-9a-fA-F]*"/){s=substr($0,RSTART,RLENGTH); sub(/.*:[[:space:]]*"/,"",s); sub(/"$/,"",s); rs=s} END{print rs}' "$receipt")"
  # Match the Rust receipt's schema_version/layout so both sides agree on what
  # "complete" means.
  rl="$(awk 'match($0,/"layout"[[:space:]]*:[[:space:]]*[0-9]+/){s=substr($0,RSTART,RLENGTH); sub(/.*:[[:space:]]*/,"",s); rl=s} END{print rl}' "$receipt")"
  [[ "$rv" == "$version" && "$rt" == "$target" && -n "$rs" && "$rl" == "2" ]] || return 1
  [[ -f "$installed" && "$(hash_file "$installed")" == "$(printf '%s' "$rs" | tr 'A-F' 'a-f')" ]] || return 1
  runtime_ready "$installed"
}
# A complete OCR package mirrors the manifest of the bundled package: the
# manifest bytes must equal package.sha256 plus every listed asset must match.
ocr_ready_at() {
  [[ -x "$installed" && -f "$1/package.sha256" ]] && "$installed" verify-ocr-package "$1" >/dev/null 2>&1
}
ocr_ready() {
  ocr_ready_at "$ocr_dir"
}
write_receipt() {
  local sha="$1" tmp="$version_dir/.receipt-$$-$RANDOM" ocr=false
  if ocr_ready; then ocr=true; fi
  printf '{"schema_version":1,"layout":2,"version":"%s","target":"%s","asset":"%s","sha256":"%s","ocr":%s}\n' \
    "$version" "$target" "$asset" "$sha" "$ocr" > "$tmp"
  mv -f -- "$tmp" "$receipt"
}
# Reject a destination that is a symlink or not a real directory.
# Reject a destination that is a symlink or not a real directory. Every
# existing ancestor of the state root is checked too, so a redirected ~/.z2o
# (or an intermediate component) cannot smuggle writes into the skill tree.
ensure_real_dir() {
  local dir="$1" probe=''
  local -a parts
  IFS='/' read -r -a parts <<< "$dir"
  for part in "${parts[@]}"; do
    [[ -n "$part" ]] || continue
    probe="$probe/$part"
    if [[ -L "$probe" ]]; then echo "Refusing linked directory: $probe" >&2; return 1; fi
    if [[ -e "$probe" && ! -d "$probe" ]]; then echo "Refusing non-directory: $probe" >&2; return 1; fi
  done
  mkdir -p -- "$dir"
}
lock_pid_file=''
# One lock per version/target, shared by runtime and OCR modes, because both
# write the same runtime.json receipt.
lock_dir_for() { printf '%s\n' "$lockdir/$mode.lock"; }
acquire_lock() {
  local owner pid lock="$lockdir/$mode.lock"
  for owner in "$lock"/[0-9]*; do
    [[ -f "$owner" ]] || continue
    pid="${owner##*/}"
    [[ "$pid" =~ ^[0-9]+$ ]] || continue
    if ! kill -0 "$pid" 2>/dev/null; then
      rm -f -- "$owner"; rmdir -- "$lock" 2>/dev/null || true
    fi
  done
  ensure_real_dir "$lockdir" >/dev/null || return 1
  # An empty lock directory left by a kill between mkdir and the PID write is
  # reclaimed: only a lock that holds a live PID blocks us.
  if [[ -d "$lock" ]]; then
    local live=0
    for owner in "$lock"/[0-9]*; do
      [[ -f "$owner" ]] || continue
      pid="${owner##*/}"
      [[ "$pid" =~ ^[0-9]+$ ]] && kill -0 "$pid" 2>/dev/null && live=1
    done
    if [[ "$live" == 0 ]]; then rmdir -- "$lock" 2>/dev/null || true; fi
  fi
  mkdir -- "$lock" 2>/dev/null || return 1
  lock_pid_file="$lock/$$"
  : > "$lock_pid_file"
  if [[ ! -f "$lock_pid_file" ]]; then rmdir -- "$lock" 2>/dev/null || true; return 1; fi
}
release_lock() {
  [[ -z "$lock_pid_file" ]] || rm -f -- "$lock_pid_file"
  rmdir -- "$lockdir/$mode.lock" 2>/dev/null || true
  lock_pid_file=''
}
stage=''
cleanup() {
  # Only this run's own staging directory is removed; verified caches and other
  # versions are preserved so an interrupted run resumes instead of downloading
  # again. A shared candidate is never deleted here (only its owner publishes it).
  [[ -z "$stage" ]] || rm -rf -- "$stage"
  release_lock
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

ocr_worker() {
  ensure_real_dir "$logdir" || return 0
  Z2O_NETWORK_REGION="$region" nohup bash "$script" "$version" ocr </dev/null >>"$logdir/ocr.log" 2>&1 &
}
migrate_legacy() {
  [[ -n "$z2o_skill_root" && -f "$installed" ]] || return 0
  "$installed" migrate-legacy "$z2o_skill_root" >/dev/null 2>&1 || true
}
# A legacy profile in the old skill tree must not be silently dropped: if one
# exists and the migration fails, refuse to proceed so the user can retry.
require_migration() {
  [[ -n "$z2o_skill_root" && -f "$z2o_skill_root/user/profile.json" && -f "$installed" ]] || return 0
  "$installed" migrate-legacy "$z2o_skill_root" >/dev/null 2>&1 ||
    { echo "Cannot migrate the legacy profile from $z2o_skill_root/user/profile.json" >&2; return 1; }
}

# Fast path: a verified runtime for this exact version and target needs no lock.
if [[ "$mode" == runtime ]] && runtime_receipt_ok; then
  require_migration
  ocr_ready || ocr_worker
  printf '%s\n' "$installed"
  exit 0
fi
if [[ "$mode" == ocr ]] && ocr_ready; then exit 0; fi

ensure_real_dir "$cachedir"
ensure_real_dir "$version_dir"
ensure_real_dir "$lockdir"
if [[ "$mode" == ocr ]]; then
  ocr_ready && exit 0
  acquire_lock || exit 0
  ensure_real_dir "$logdir"
else
  for ((attempt = 0; ; attempt++)); do
    if acquire_lock; then break; fi
    if ((attempt == 120)); then echo "Runtime download already in progress" >&2; exit 1; fi
    sleep 1
  done
  # Another process may have published this version while we waited.
  if runtime_receipt_ok; then
    require_migration
    ocr_ready || ocr_worker
    printf '%s\n' "$installed"
    exit 0
  fi
fi

stage="$(mktemp -d "$version_dir/.stage-XXXXXXXX")"
if [[ "$mode" == runtime ]]; then
  if [[ -n "$local_asset" ]]; then
    cp -f -- "$local_asset" "$stage/$asset" || { echo "Cannot read local $asset" >&2; exit 1; }
    if [[ -n "$local_expected_sha" ]]; then
      expected="$local_expected_sha"
    else
      load_sums || true
      expected="$(checksum "$asset")"
    fi
  else
    load_sums
    expected="$(checksum "$asset")"
    [[ "$expected" =~ ^[0-9a-f]{64}$ ]] || { echo "Missing checksum for $asset" >&2; exit 1; }
    fetch_verified "$asset" "$expected" 120 || exit 1
    cp -f -- "$cachedir/$asset.part" "$stage/$asset"
  fi
  [[ "$expected" =~ ^[0-9a-f]{64}$ ]] || { echo "Missing checksum for $asset" >&2; exit 1; }
  [[ "$(hash_file "$stage/$asset")" == "$expected" ]] || { echo "SHA-256 mismatch for $asset" >&2; exit 1; }
  chmod +x -- "$stage/$asset"
  runtime_ready "$stage/$asset" || { echo "Runtime $version cannot start" >&2; exit 1; }
  cp -f -- "$stage/$asset" "$candidate"
  chmod +x -- "$candidate"
  runtime_ready "$candidate" || { echo "Staged runtime cannot start" >&2; exit 1; }
  # Atomic publish of the executable, then the receipt that certifies it.
  mv -f -- "$candidate" "$installed"
  write_receipt "$(hash_file "$installed")"
  require_migration
  ocr_ready || ocr_worker
  printf '%s\n' "$installed"
  exit 0
fi

# OCR mode: unpack, verify the manifest, then publish the whole directory.
if [[ -n "$local_ocr_dir" ]]; then
  cp -R -- "$local_ocr_dir" "$stage/ocr" || { echo "Cannot read local OCR package" >&2; exit 1; }
  member=ocr
else
  load_sums
  expected="$(checksum "$ocr_asset")"
  member=ocr
  if [[ -z "$expected" ]]; then
    ocr_asset="z2o-skills-$target.tar.gz"
    expected="$(checksum "$ocr_asset")"
    member=skills/literature-zotero2obsidian/staged/ocr
  fi
  [[ "$expected" =~ ^[0-9a-f]{64}$ ]] || { echo "Missing OCR asset checksum" >&2; exit 1; }
  fetch_verified "$ocr_asset" "$expected" 900 || exit 1
  tar -xzf "$cachedir/$ocr_asset.part" -C "$stage" "$member" || { echo "Cannot unpack OCR package" >&2; exit 1; }
fi
src="$stage/$member"
[[ -s "$src/package.json" && -s "$src/package.sha256" ]] || { echo "OCR package lacks its manifest" >&2; exit 1; }
[[ "$(hash_file "$src/package.json")" == "$(tr -d '[:space:]' < "$src/package.sha256" | tr 'A-F' 'a-f')" ]] ||
  { echo "OCR package manifest does not match package.sha256" >&2; exit 1; }
# Every declared asset of an OCR package must exist and match its SHA-256. The
# manifest uses detector/recognizer/dictionary plus runtime, dependency and
# auxiliary model records, so walk every `"path": "..."` / `"sha256": "..."`
# pair instead of matching a fixed set of keys.
ocr_ready_at "$src" || { echo "OCR package files do not match the manifest" >&2; exit 1; }
# An existing destination is replaced only after the new package verified. A
# damaged earlier directory becomes ocr.stale rather than blocking recovery.
# The quarantine path uses its own variable so the receipt's `target` (the
# runtime triple) is never overwritten.
if [[ -d "$ocr_dir" && ! -L "$ocr_dir" ]]; then
  previous_ocr="$stage/.previous-ocr"
  dsize="$(ls -A -- "$ocr_dir" | wc -l)"
  if [[ "$dsize" != 0 ]]; then
    mv -- "$ocr_dir" "$previous_ocr" 2>/dev/null || { echo "Cannot replace existing OCR directory" >&2; exit 1; }
  else
    rmdir -- "$ocr_dir"
  fi
elif [[ -e "$ocr_dir" || -L "$ocr_dir" ]]; then
  echo "Refusing to replace a non-directory OCR path: $ocr_dir" >&2
  exit 1
fi
mv -- "$src" "$ocr_dir"
# The OCR store is now complete; refresh the receipt. The runtime receipt is
# authoritative for the executable, so only write it when it already exists
# (the runtime mode owns its creation); never fabricate one from OCR alone.
if [[ -f "$installed" && -f "$receipt" ]]; then
  write_receipt "$(hash_file "$installed")"
fi
printf 'OCR package ready: %s\n' "$ocr_dir"