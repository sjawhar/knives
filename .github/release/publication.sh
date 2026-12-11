#!/usr/bin/env bash
# Recover only with GitHub's re-run of FAILED JOBS in the same run. The retained
# successful Build outputs select its immutable artifact ID and independently
# bind these bytes. Re-run-all is not recovery: Determine Version will step aside
# after tagging. Never rebuild, replace an expired artifact, or hand-upload assets.
# Run from the source checkout, not current main. Version commits do not change
# this helper. Both the workflow and c-resume.sh invoke these entry points.
set -euo pipefail

fail() { printf '%s\n' "$*" >&2; exit 1; }
output() { printf '%s=%s\n' "$1" "$2" >> "$GITHUB_OUTPUT"; }
sha256() { local value; value=$(sha256sum "$1"); printf '%s\n' "${value%% *}"; }

emit_producer() {
  printf 'source=%s\nrun=%s\nattempt=%s\nversion=%s\narchive=%s\nsha256=%s\n' \
    "$SOURCE_SHA" "$RUN_ID" "$BUILD_ATTEMPT" "$VERSION" "$archive" "$1"
}

record() {
  local digest
  digest=$(sha256 "$archive")
  emit_producer "$digest" > release.producer
  output archive_sha256 "$digest"
  output attempt "$BUILD_ATTEMPT"
}

validate_producer() {
  # EXPECTED_ARCHIVE_SHA256 is a retained Build JOB OUTPUT, not a value trusted
  # from the downloaded sidecar. Rewriting both an archive and its sidecar fails.
  printf 'Checking producer binding: source=%s run=%s attempt=%s\n' "$SOURCE_SHA" "$RUN_ID" "$BUILD_ATTEMPT"
  emit_producer "$EXPECTED_ARCHIVE_SHA256" > "$scratch/expected.producer"
  cmp -s "$scratch/expected.producer" "$ARTIFACT_DIR/release.producer" || fail 'producer binding mismatch'
  [[ $(sha256 "$ARTIFACT_DIR/$archive") == "$EXPECTED_ARCHIVE_SHA256" ]] || fail 'original Build archive digest mismatch'
}

validate_executable() {
  local member="${archive%.tar.gz}/bin/knives" reported
  # Extract only the executable to a fixed path, never archive-supplied paths.
  tar tzf "$ARTIFACT_DIR/$archive" > "$scratch/members" || fail 'archive cannot be read'
  [[ $(awk -v member="$member" '$0 == member { count++ } END { print count+0 }' "$scratch/members") == 1 ]] || fail 'archive must contain exactly one executable'
  tar xOzf "$ARTIFACT_DIR/$archive" "$member" > "$scratch/knives"
  chmod 700 "$scratch/knives"
  reported=$("$scratch/knives" --version) || fail 'packaged executable version read failed'
  [[ "$reported" == "knives $VERSION" ]] || fail "packaged executable version mismatch: $reported"
}

validate_artifact() {
  local files
  shopt -s nullglob
  files=("$ARTIFACT_DIR"/*.tar.gz)
  [[ ${#files[@]} == 1 && ${files[0]} == "$ARTIFACT_DIR/$archive" ]] || fail 'archive filename mismatch'
  # Producer identity and independent digest are checked BEFORE executing bytes.
  validate_producer
  validate_executable
  printf '%s  ./%s\n' "$EXPECTED_ARCHIVE_SHA256" "$archive" > "$ARTIFACT_DIR/SHA256SUMS"
}

expected_version_tree() {
  local path mode blob
  export GIT_INDEX_FILE="$scratch/index"
  git read-tree "$SOURCE_SHA"
  for path in Cargo.toml Cargo.lock fuzz/Cargo.lock package.json .claude-plugin/plugin.json; do
    git show "$SOURCE_SHA:$path" > "$scratch/before"
    # This is an exact transformation of the SOURCE, not an allowed-path check.
    # Unrelated edits even within a version file change the resulting tree hash.
    awk -v version="$VERSION" -v path="$path" '
      BEGIN { changed = 0; package = 0; knives = 0 }
      path == "Cargo.toml" && /^\[/ { package = ($0 == "[package]") }
      path ~ /Cargo.lock$/ && /^\[\[package\]\]$/ { knives = 0 }
      path ~ /Cargo.lock$/ && /^name = "knives"$/ { knives = 1 }
      (path == "Cargo.toml" && package && /^version = "/) ||
      (path ~ /Cargo.lock$/ && knives && /^version = "/) {
        sub(/"[^"]*"/, "\"" version "\""); changed++; print; next
      }
      path ~ /\.json$/ && /^  "version": "[^"]*",?$/ {
        sub(/: "[^"]*"/, ": \"" version "\""); changed++
      }
      { print }
      END { if (changed != 1) exit 1 }
    ' "$scratch/before" > "$scratch/after" || fail "cannot identify exactly one knives version in $path"
    mode=$(git ls-tree "$SOURCE_SHA" -- "$path"); mode=${mode%% *}
    blob=$(git hash-object -w "$scratch/after")
    git update-index --add --cacheinfo "$mode,$blob,$path"
  done
  expected_tree=$(git write-tree)
  unset GIT_INDEX_FILE
}

read_refs() {
  local refs oid ref tag_oid=''
  refs=$(git ls-remote origin refs/heads/main "refs/tags/$tag") || fail 'remote ref read failed'
  main_oid=''
  while read -r oid ref; do
    case "$ref" in
      refs/heads/main) main_oid=$oid ;;
      "refs/tags/$tag") tag_oid=$oid ;;
    esac
  done <<< "$refs"
  [[ -n "$main_oid" ]] || fail 'remote main is missing'
  git fetch --quiet --no-tags origin '+refs/heads/main:refs/remotes/origin/main'
  [[ $(git rev-parse refs/remotes/origin/main) == "$main_oid" ]] || fail 'main changed during ref read'
  target=''
  if [[ -n "$tag_oid" ]]; then
    # Fetch objects without moving any local or remote tag.
    git fetch --quiet --no-tags origin "refs/tags/$tag"
    [[ $(git rev-parse FETCH_HEAD) == "$tag_oid" ]] || fail 'tag changed during ref read'
    target=$(git rev-parse 'FETCH_HEAD^{commit}') || fail 'tag does not identify a commit'
  fi
}

validate_tag_identity() {
  local parents source_tree
  source_tree=$(git rev-parse "$SOURCE_SHA^{tree}")
  if [[ "$target" == "$SOURCE_SHA" ]]; then
    [[ "$expected_tree" == "$source_tree" ]] || fail 'source tag does not contain intended version'
  else
    parents=$(git show -s --format=%P "$target")
    [[ "$parents" == "$SOURCE_SHA" && "$expected_tree" != "$source_tree" && $(git rev-parse "$target^{tree}") == "$expected_tree" ]] || fail 'tag is not the exact intended one-parent version commit'
  fi
}

validate_existing_tag() {
  validate_tag_identity
  git merge-base --is-ancestor "$target" "$main_oid" || fail 'own tag is no longer reachable from main'
}

# Only an actual HTTP 404 is not-found. A gh failure, 403, 5xx or malformed
# response is unread evidence, never an absent release. Drafts need the list
# fallback because GitHub may hide them from the by-tag endpoint.
release_by_tag() {
  local rc=0 status
  gh api --include "repos/$GITHUB_REPOSITORY/releases/tags/$tag" > "$scratch/http" 2> "$scratch/http.err" || rc=$?
  IFS=' ' read -r _ status _ < "$scratch/http"
  if [[ "$status" == 404 && $rc != 0 ]]; then return 4; fi
  if [[ "$status" != 200 || $rc != 0 ]]; then cat "$scratch/http.err" >&2; return 1; fi
  awk 'body { print } /^\r?$/ { body = 1 }' "$scratch/http" > "$scratch/release.json"
  jq -e 'type == "object" and (.id | type == "number") and (.draft | type == "boolean")' "$scratch/release.json" >/dev/null || return 1
}

read_release() {
  local rc=0 count id name
  release_state=absent
  missing_archive=true
  missing_checksums=true
  release_by_tag || rc=$?
  if [[ $rc == 4 ]]; then
    gh api --paginate --slurp "repos/$GITHUB_REPOSITORY/releases?per_page=100" > "$scratch/releases.json" || return 1
    jq -e 'type == "array" and all(.[]; type == "array")' "$scratch/releases.json" >/dev/null || return 1
    jq --arg tag "$tag" '[.[][] | select(.tag_name == $tag)]' "$scratch/releases.json" > "$scratch/matches.json" || return 1
    count=$(jq 'length' "$scratch/matches.json") || return 1
    [[ "$count" != 0 ]] || return 0
    [[ "$count" == 1 ]] || return 1
    jq '.[0]' "$scratch/matches.json" > "$scratch/release.json" || return 1
  elif [[ $rc != 0 ]]; then
    return 1
  fi
  jq -e --arg tag "$tag" '.tag_name == $tag and (.id | type == "number") and (.draft | type == "boolean")' "$scratch/release.json" >/dev/null || return 1
  release_id=$(jq -r '.id' "$scratch/release.json") || return 1
  if [[ $(jq '.draft' "$scratch/release.json") == true ]]; then release_state=draft; else release_state=published; fi
  gh api --paginate --slurp "repos/$GITHUB_REPOSITORY/releases/$release_id/assets?per_page=100" > "$scratch/assets.json" || return 1
  jq -e 'type == "array" and all(.[]; type == "array")' "$scratch/assets.json" >/dev/null || return 1
  for name in "$archive" SHA256SUMS; do
    count=$(jq --arg name "$name" '[.[][] | select(.name == $name)] | length' "$scratch/assets.json") || return 1
    [[ "$count" != 0 ]] || continue
    [[ "$count" == 1 ]] || return 1
    id=$(jq -r --arg name "$name" '.[][] | select(.name == $name) | .id' "$scratch/assets.json") || return 1
    [[ "$id" =~ ^[0-9]+$ ]] || return 1
    gh api -H 'Accept: application/octet-stream' "repos/$GITHUB_REPOSITORY/releases/assets/$id" > "$scratch/asset" || return 1
    cmp -s "$scratch/asset" "$ARTIFACT_DIR/$name" || { printf 'conflicting release asset: %s\n' "$name" >&2; return 1; }
    if [[ "$name" == "$archive" ]]; then missing_archive=false; else missing_checksums=false; fi
  done
}

push_release_refs() {
  git push --atomic origin "$target:refs/heads/main" "refs/tags/$tag"
}

create_tag() {
  local source_tree
  source_tree=$(git rev-parse "$SOURCE_SHA^{tree}")
  target=$SOURCE_SHA
  if [[ "$expected_tree" != "$source_tree" ]]; then
    target=$(printf 'chore: release %s [skip ci]\n' "$tag" | git -c user.name='github-actions[bot]' -c user.email='41898282+github-actions[bot]@users.noreply.github.com' commit-tree "$expected_tree" -p "$SOURCE_SHA")
  fi
  git tag "$tag" "$target"
  push_release_refs
}

prepare() {
  validate_artifact
  expected_version_tree
  read_refs
  if [[ -n "$target" ]]; then
    validate_existing_tag
  elif [[ "$main_oid" != "$SOURCE_SHA" ]]; then
    output outcome step-aside
    output publish false
    printf 'main advanced beyond source; its own run will release\n'
    return
  fi
  read_release || fail 'release or asset read/validation failed'
  if [[ "$release_state" == published && "$missing_archive" == false && "$missing_checksums" == false ]]; then
    [[ -n "$target" ]] || fail 'release exists without its tag'
    output outcome complete
    output publish false
    return
  fi
  if [[ -z "$target" ]]; then
    create_tag
    output outcome tagged
  else
    output outcome resume
  fi
  output publish true
}

publish() {
  [[ -s ${ATTESTATION_BUNDLE:-} ]] || fail 'required workflow attestation did not produce a bundle'
  validate_artifact
  expected_version_tree
  read_refs
  [[ -n "$target" ]] || fail 'publication tag is missing'
  validate_existing_tag
  read_release || fail 'release or asset read/validation failed'
  if [[ "$release_state" == absent ]]; then
    # Create as a draft: uploads must succeed before anything becomes published.
    gh release create "$tag" --repo "$GITHUB_REPOSITORY" --verify-tag --draft \
      --title "$tag" --generate-notes "$ARTIFACT_DIR/$archive" "$ARTIFACT_DIR/SHA256SUMS"
    read_release || fail 'created release or asset read/validation failed'
    [[ "$release_state" != absent ]] || fail 'created release could not be read'
  else
    local assets=()
    [[ "$missing_archive" == false ]] || assets+=("$ARTIFACT_DIR/$archive")
    [[ "$missing_checksums" == false ]] || assets+=("$ARTIFACT_DIR/SHA256SUMS")
    if [[ ${#assets[@]} != 0 ]]; then
      # No --clobber: a concurrent conflicting upload must fail, not replace.
      gh release upload "$tag" --repo "$GITHUB_REPOSITORY" "${assets[@]}"
    fi
  fi
  if [[ "$release_state" == draft ]]; then
    # GitHub defaults newly published releases to latest. Its legacy policy
    # uses creation date and semantic version, so late recovery cannot demote
    # a newer installer release while first/newer releases still become latest.
    # A draft PATCH without tag_name drops the tag: GitHub would publish it as
    # untagged-* and create that tag. Repeat the validated tag, as gh release edit does.
    gh api --method PATCH "repos/$GITHUB_REPOSITORY/releases/$release_id" \
      -F draft=false -f make_latest=legacy -f tag_name="$tag" > /dev/null
  fi
}

main() {
  [[ ${VERSION:-} =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || fail 'invalid release version'
  [[ ${SOURCE_SHA:-} =~ ^[0-9a-f]{40}$ && ${RUN_ID:-} =~ ^[0-9]+$ && ${BUILD_ATTEMPT:-} =~ ^[0-9]+$ ]] || fail 'invalid producer identity inputs'
  archive="knives-v${VERSION}-linux-x86_64.tar.gz"
  if [[ ${1:-} == record ]]; then record; return; fi
  [[ ${EXPECTED_ARCHIVE_SHA256:-} =~ ^[0-9a-f]{64}$ ]] || fail 'missing original Build digest output'
  : "${GITHUB_REPOSITORY:?}" "${GITHUB_OUTPUT:?}" "${ARTIFACT_DIR:?}"
  tag="v$VERSION"
  scratch=$(mktemp -d "${RUNNER_TEMP:-${TMPDIR:?}}/release-publication.XXXXXXXX")
  trap 'rm -rf -- "$scratch"' EXIT
  case ${1:-} in
    prepare) prepare ;;
    publish) publish ;;
    *) fail 'usage: publication.sh record|prepare|publish' ;;
  esac
}
main "$@"
