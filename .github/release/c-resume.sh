#!/usr/bin/env bash
# Git/shell-only c-resume proof (no Rust, network, credentials or production refs).
# Prerequisites: Bash, Git, jq, GNU coreutils/awk/sed, and tar/gzip.
# Controls also require Mike Farah yq v4 and historical OLD_COMMIT to be
# available in the enclosing checkout. No installation or cleanup is automatic.
#
# evidence=$(mktemp -d "${TMPDIR:?}/infra8930-evidence.XXXXXXXX")
# bash .github/release/c-resume.sh "$evidence"
# Evidence is durable, including failed assertions and each mutant's fresh repo.
# Optional: ... "$evidence" normal|controls|CASE_NAME to split bounded batches.
# A result is based on actual helper effects, not a source/workflow text assertion.
set -euo pipefail
SELF=$(realpath "$0")
HERE=${SELF%/*}
PRODUCTION="$HERE/publication.sh"
VERSION=7.2.3
ARCHIVE="knives-v$VERSION-linux-x86_64.tar.gz"
OLD_COMMIT=8848281cac2d4881fec6d0d165624f520ca3be6b

fail() { printf 'ASSERTION FAILED: %s\n' "$*" >&2; exit 1; }
check() { "$@" || fail "$(printf '%q ' "$@")"; }
file_has() { grep -Fqx -- "$2" "$1"; }
hash() { local value; value=$(sha256sum "$1"); printf '%s\n' "${value%% *}"; }
refs() { git --git-dir="$CASE_DIR/remote.git" show-ref --dereference | LC_ALL=C sort; }
asset_map() {
  jq -S . "$CASE_DIR/github/release.json"
  jq -S . "$CASE_DIR/github/assets.json"
  jq -S . "$CASE_DIR/github/other-releases.json"
  find "$CASE_DIR/github/bytes" -type f -print0 | LC_ALL=C sort -z | xargs -0 -r sha256sum
}
snapshot_latest() {
  local phase=$1 rc=0
  printf 'gh api %q\n' "repos/$GITHUB_REPOSITORY/releases/latest" >> "$CASE_DIR/argv"
  gh api "repos/$GITHUB_REPOSITORY/releases/latest" > "$CASE_DIR/latest.$phase.stdout" 2> "$CASE_DIR/latest.$phase.stderr" || rc=$?
  printf '%s\n' "$rc" > "$CASE_DIR/latest.$phase.rc"
  cp "$CASE_DIR/github/latest.json" "$CASE_DIR/latest.$phase.json"
}
snapshot_by_tag() {
  local rc=0
  printf 'gh api --include %q\n' "repos/$GITHUB_REPOSITORY/releases/tags/v$VERSION" >> "$CASE_DIR/argv"
  gh api --include "repos/$GITHUB_REPOSITORY/releases/tags/v$VERSION" > "$CASE_DIR/by-tag.after.http" 2> "$CASE_DIR/by-tag.after.stderr" || rc=$?
  printf '%s\n' "$rc" > "$CASE_DIR/by-tag.after.rc"
  awk 'NR == 1 { print $2 }' "$CASE_DIR/by-tag.after.http" > "$CASE_DIR/by-tag.after.status"
  awk 'body { print } /^\r?$/ { body = 1 }' "$CASE_DIR/by-tag.after.http" > "$CASE_DIR/by-tag.after.json"
}

commit() { git -c commit.gpgsign=false commit --quiet -m "$1"; }
set_versions() {
  # Independent fixture construction: five known fixture layouts, not production
  # expected_version_tree. Wrong edits here cannot bless the helper's output.
  local v=$1
  printf '[package]\nname = "knives"\nversion = "%s"\ndescription = "unchanged"\n[dependencies]\nother = "1"\n' "$v" > Cargo.toml
  printf '{\n  "name": "fixture",\n  "version": "%s",\n  "description": "unchanged"\n}\n' "$v" > package.json
  printf '{\n  "name": "knives",\n  "version": "%s",\n  "description": "unchanged"\n}\n' "$v" > .claude-plugin/plugin.json
  local path
  for path in Cargo.lock fuzz/Cargo.lock; do
    printf '# lockfile format is not the package version\nversion = 4\n\n[[package]]\nname = "knives"\nversion = "%s"\ndependencies = ["other"]\n\n[[package]]\nname = "knives-fuzz"\nversion = "0.0.0"\n\n[[package]]\nname = "other"\nversion = "1.0.0"\n' "$v" > "$path"
  done
}
fixture_commit() {
  git add Cargo.toml Cargo.lock fuzz/Cargo.lock package.json .claude-plugin/plugin.json unrelated
  commit "$1"
  git rev-parse HEAD
}

install_hooks() {
  cat > "$CASE_DIR/remote.git/hooks/pre-receive" <<'HOOK'
#!/usr/bin/env bash
set -euo pipefail
log="$GIT_DIR/../hook.batches"
printf 'BEGIN\n' >> "$log"
while read -r old new ref; do
  printf '%s %s %s\n' "$old" "$new" "$ref" >> "$log"
  if [[ "$old" != 0000000000000000000000000000000000000000 ]]; then
    [[ "$ref" != refs/tags/* ]] || exit 1
    git merge-base --is-ancestor "$old" "$new" || exit 1
  fi
done
printf 'END\n' >> "$log"
HOOK
  cat > "$CASE_DIR/remote.git/hooks/update" <<'HOOK'
#!/usr/bin/env bash
set -euo pipefail
printf '%s %s %s\n' "$1" "$2" "$3" >> "$GIT_DIR/../hook.updates"
# Deliberately NOT pre-receive: permit main and reject ONLY the tag. Removing
# --atomic from a single push really does advance main under this hook.
if [[ -e "$GIT_DIR/../reject-tag" && "$1" == refs/tags/* ]]; then exit 1; fi
HOOK
  chmod +x "$CASE_DIR/remote.git/hooks/pre-receive" "$CASE_DIR/remote.git/hooks/update"
  git --git-dir="$CASE_DIR/remote.git" config core.hooksPath "$CASE_DIR/remote.git/hooks"
}

setup_case() {
  local case_name=$1 base_version=7.2.2 own=false ahead=false
  case "$case_name" in
    b|d|e-*) base_version=$VERSION ;;
  esac
  case "$case_name" in
    c|c-ahead|d|e-*|f-*|g-*|h-filename-tag|h-executable-tag|i-source-tag|i-run-tag|j|k-tag|asset-*|digest-tag|digest-bytes-tag|latest-older-*|created-*) own=true ;;
  esac
  mkdir -p "$CASE_DIR/github/bytes" "$CASE_DIR/bin" "$CASE_DIR/runner" "$CASE_DIR/scratch" "$CASE_DIR/build"
  : > "$CASE_DIR/gh.calls"; : > "$CASE_DIR/events"; : > "$CASE_DIR/writes"
  : > "$CASE_DIR/hook.batches"; : > "$CASE_DIR/hook.updates"
  : > "$CASE_DIR/executable.calls"
  printf 'null\n' > "$CASE_DIR/github/release.json"
  printf '[]\n' > "$CASE_DIR/github/assets.json"
  printf '[]\n' > "$CASE_DIR/github/other-releases.json"
  printf 'null\n' > "$CASE_DIR/github/latest.json"
  cp "$HERE/fixture-gh.sh" "$CASE_DIR/bin/gh"
  chmod +x "$CASE_DIR/bin/gh"
  git init --quiet --bare "$CASE_DIR/remote.git"
  git init --quiet -b main "$CASE_DIR/runner"
  cd "$CASE_DIR/runner"
  git config user.name 'Release fixture'
  git config user.email 'release-fixture@example.invalid'
  git config commit.gpgsign false
  mkdir -p .claude-plugin fuzz
  printf 'source content\n' > unrelated
  set_versions "$base_version"
  SOURCE_SHA=$(GIT_AUTHOR_DATE=2026-01-01T00:00:00Z GIT_COMMITTER_DATE=2026-01-01T00:00:00Z fixture_commit 'source')
  export SOURCE_SHA
  export GIT_AUTHOR_DATE=2026-01-02T00:00:00Z GIT_COMMITTER_DATE=2026-01-02T00:00:00Z
  local source_tree
  source_tree=$(git rev-parse HEAD:)
  set_versions "$VERSION"
  git add Cargo.toml Cargo.lock fuzz/Cargo.lock package.json .claude-plugin/plugin.json
  expected_tree=$(git write-tree)
  printf '%s\n' "$expected_tree" > "$CASE_DIR/expected.tree"
  # Setup refs are written before hooks are installed; the helper's pushes are
  # the only update batches logged. Each case has its own fresh bare remote.
  intended=$SOURCE_SHA
  if [[ "$expected_tree" != "$source_tree" ]]; then
    intended=$(printf 'fixture version commit\n' | git commit-tree "$expected_tree" -p "$SOURCE_SHA")
  fi
  git restore --source="$SOURCE_SHA" --staged --worktree .
  local main=$SOURCE_SHA target=$intended other previous_tag='' previous_oid=''
  case "$case_name" in
    c-ahead) ahead=true ;;
    g-two-parents)
      other=$(printf 'other parent\n' | git commit-tree "$source_tree" -p "$SOURCE_SHA")
      target=$(printf 'merge tag\n' | git commit-tree "$expected_tree" -p "$SOURCE_SHA" -p "$other") ;;
    g-wrong-parent)
      other=$(printf 'other parent\n' | git commit-tree "$source_tree" -p "$SOURCE_SHA")
      target=$(printf 'wrong parent\n' | git commit-tree "$expected_tree" -p "$other") ;;
    g-outside|g-inside)
      set_versions "$VERSION"
      if [[ "$case_name" == g-outside ]]; then printf 'unexpected content\n' >> unrelated; else printf '# unexpected version-file content\n' >> Cargo.toml; fi
      git add .
      other=$(git write-tree)
      target=$(printf 'unexpected content\n' | git commit-tree "$other" -p "$SOURCE_SHA")
      git restore --source="$SOURCE_SHA" --staged --worktree . ;;
    g-wrong-version)
      set_versions 9.9.9
      git add .
      other=$(git write-tree)
      target=$(printf 'wrong version\n' | git commit-tree "$other" -p "$SOURCE_SHA")
      git restore --source="$SOURCE_SHA" --staged --worktree . ;;
    g-source-wrong-version) target=$SOURCE_SHA ;;
    l) ahead=true ;;
  esac
  if [[ "$own" == true ]]; then
    main=$target
    git push --quiet "$CASE_DIR/remote.git" "$target:refs/tags/v$VERSION"
  fi
  if [[ "$ahead" == true ]]; then main=$(printf 'main advanced\n' | git commit-tree "$expected_tree" -p "$main"); fi
  if [[ "$case_name" == j ]]; then
    main=$(printf 'rewritten main\n' | git commit-tree "$source_tree")
  fi
  case "$case_name" in
    a-bump)
      previous_tag=v7.2.2 previous_oid=$SOURCE_SHA
      git push --quiet "$CASE_DIR/remote.git" "$previous_oid:refs/tags/$previous_tag"
      ;;
    latest-older-*|created-*)
      set_versions 7.2.4
      git add Cargo.toml Cargo.lock fuzz/Cargo.lock package.json .claude-plugin/plugin.json
      other=$(git write-tree)
      main=$(printf 'newer published release\n' | GIT_AUTHOR_DATE=2026-01-03T00:00:00Z GIT_COMMITTER_DATE=2026-01-03T00:00:00Z git commit-tree "$other" -p "$main")
      git restore --source="$SOURCE_SHA" --staged --worktree .
      previous_tag=v7.2.4 previous_oid=$main
      git push --quiet "$CASE_DIR/remote.git" "$previous_oid:refs/tags/$previous_tag"
      ;;
  esac
  git push --quiet "$CASE_DIR/remote.git" "$main:refs/heads/main"
  git --git-dir="$CASE_DIR/remote.git" symbolic-ref HEAD refs/heads/main
  git remote add origin "$CASE_DIR/remote.git"
  git fetch --quiet --no-tags origin '+refs/heads/main:refs/remotes/origin/main'
  # Remain detached at the ORIGINAL source, as actions/checkout ref: github.sha
  # does on first execution and failed-job re-runs, even with main at/ahead of tag.
  git checkout --quiet --detach "$SOURCE_SHA"
  install_hooks
  [[ "$case_name" != a-reject-tag ]] || : > "$CASE_DIR/reject-tag"

  local build_version=$VERSION reported=$VERSION producer_source=$SOURCE_SHA producer_run=12345
  case "$case_name" in h-filename-*) build_version=9.9.9 ;; h-executable-*) reported=9.9.9 ;; esac
  local staging="knives-v$build_version-linux-x86_64"
  mkdir -p "$CASE_DIR/build/$staging/bin"
  {
    printf '#!/bin/sh\n'
    printf 'printf "%%s\\n" "$*" >> "$CASE_DIR/executable.calls"\n'
    printf 'printf "knives %s\\n"\n' "$reported"
  } > "$CASE_DIR/build/$staging/bin/knives"
  chmod +x "$CASE_DIR/build/$staging/bin/knives"
  (cd "$CASE_DIR/build" && tar czf "$staging.tar.gz" "$staging")
  mkdir artifacts
  cp "$CASE_DIR/build/$staging.tar.gz" artifacts/
  local fixture_archive_sha256
  fixture_archive_sha256=$(hash "artifacts/$staging.tar.gz")
  case "$case_name" in i-source-*) producer_source=1111111111111111111111111111111111111111 ;; i-run-*) producer_run=99999 ;; esac
  # Exercise the real Build-side writer, then compare it with independently
  # constructed expected producer bytes. (i) changes only source OR run; the
  # archive digest, filename and executable all remain valid.
  printf 'source=%s\nrun=%s\nattempt=1\nversion=%s\narchive=%s\nsha256=%s\n' \
    "$producer_source" "$producer_run" "$build_version" "$staging.tar.gz" "$fixture_archive_sha256" > "$CASE_DIR/expected.producer"
  printf 'VERSION=%q SOURCE_SHA=%q RUN_ID=%q BUILD_ATTEMPT=1 bash %q record\n' \
    "$build_version" "$producer_source" "$producer_run" "$PRODUCTION" >> "$CASE_DIR/argv"
  : > "$CASE_DIR/record.GITHUB_OUTPUT"
  (
    cd "$CASE_DIR/build"
    VERSION=$build_version SOURCE_SHA=$producer_source RUN_ID=$producer_run BUILD_ATTEMPT=1 \
      GITHUB_OUTPUT="$CASE_DIR/record.GITHUB_OUTPUT" bash "$PRODUCTION" record
  ) > "$CASE_DIR/record.stdout" 2> "$CASE_DIR/record.stderr"
  printf '0\n' > "$CASE_DIR/record.rc"
  EXPECTED_ARCHIVE_SHA256=$(sed -n 's/^archive_sha256=//p' "$CASE_DIR/record.GITHUB_OUTPUT")
  BUILD_ATTEMPT=$(sed -n 's/^attempt=//p' "$CASE_DIR/record.GITHUB_OUTPUT")
  export EXPECTED_ARCHIVE_SHA256 BUILD_ATTEMPT
  cp "$CASE_DIR/build/release.producer" "$CASE_DIR/record.producer"
  check cmp -s "$CASE_DIR/expected.producer" "$CASE_DIR/record.producer"
  cp "$CASE_DIR/record.producer" artifacts/release.producer
  mkdir "$CASE_DIR/original-build"
  cp "$CASE_DIR/build/$staging.tar.gz" "$CASE_DIR/record.producer" "$CASE_DIR/original-build/"
  printf '%s  ./%s\n' "$fixture_archive_sha256" "$ARCHIVE" > "$CASE_DIR/expected.SHA256SUMS"
  if [[ "$case_name" == digest-* ]]; then
    # Swap executable bytes. Exercise both an unchanged producer sidecar and a
    # sidecar rewritten to agree with the substitute, against the retained SHA.
    printf '# rebuilt bytes\n' >> "$CASE_DIR/build/$staging/bin/knives"
    (cd "$CASE_DIR/build" && tar czf "$staging.tar.gz" "$staging")
    cp "$CASE_DIR/build/$staging.tar.gz" artifacts/
    if [[ "$case_name" != digest-bytes-* ]]; then
      sed "s/^sha256=.*/sha256=$(hash "artifacts/$staging.tar.gz")/" artifacts/release.producer > "$CASE_DIR/rebuilt.producer"
      cp "$CASE_DIR/rebuilt.producer" artifacts/release.producer
    fi
  fi
  case "$case_name" in
    e-*|f-*|asset-*|latest-older-draft|latest-older-published-missing|latest-older-complete)
      local draft=false subset=both created_at
      case "$case_name" in e-draft-*|latest-older-draft) draft=true ;; esac
      case "$case_name" in
        *-none) subset=none ;;
        *-archive|latest-older-draft|latest-older-published-missing) subset=archive ;;
        *-sums) subset=sums ;;
      esac
      created_at=$(git show -s --format=%cI "$target")
      jq -n --arg tag "v$VERSION" --argjson draft "$draft" --arg created "$created_at" \
        '{id:10, tag_name:$tag, draft:$draft, prerelease:false, created_at:$created,
          published_at:(if $draft then null else "2026-01-02T12:00:00Z" end)}' > "$CASE_DIR/github/release.json"
      # Force expected assets onto a later API page in the full subset cases.
      if [[ "$subset" == both ]]; then
        jq -n '[range(100) | {id:(. + 2000), name:("unrelated-" + tostring)}]' > "$CASE_DIR/github/assets.json"
      fi
      if [[ "$subset" == both || "$subset" == archive ]]; then seed_asset 501 "$ARCHIVE" "artifacts/$ARCHIVE"; fi
      if [[ "$subset" == both || "$subset" == sums ]]; then seed_asset 502 SHA256SUMS "$CASE_DIR/expected.SHA256SUMS"; fi
      case "$case_name" in
        f-archive) printf 'conflicting archive\n' > "$CASE_DIR/github/bytes/501" ;;
        f-sums) printf 'conflicting checksums\n' > "$CASE_DIR/github/bytes/502" ;;
        asset-list-error) : > "$CASE_DIR/github/assets-error" ;;
        asset-download-error) : > "$CASE_DIR/github/download-error" ;;
        asset-page-error) : > "$CASE_DIR/github/asset-page-error" ;;
      esac
      if [[ "$draft" == true ]]; then : > "$CASE_DIR/github/release-page-two"; fi
      ;;
    k-no-tag|k-tag) : > "$CASE_DIR/github/read-error-once" ;;
    k-list-error) : > "$CASE_DIR/github/list-error-once" ;;
    k-page-error) : > "$CASE_DIR/github/release-page-two"; : > "$CASE_DIR/github/page-error-once" ;;
    created-list-error) : > "$CASE_DIR/github/list-after-create-error" ;;
    created-still-absent) : > "$CASE_DIR/github/hidden-release" ;;
  esac
  if [[ -n "$previous_tag" ]]; then
    printf 'existing archive for %s\n' "$previous_tag" > "$CASE_DIR/github/bytes/901"
    printf '%s  ./knives-%s-linux-x86_64.tar.gz\n' "$(hash "$CASE_DIR/github/bytes/901")" "$previous_tag" > "$CASE_DIR/github/bytes/902"
    jq -n --arg tag "$previous_tag" --arg created "$(git show -s --format=%cI "$previous_oid")" \
      '[{id:20, tag_name:$tag, draft:false, prerelease:false, created_at:$created,
        published_at:"2026-01-03T12:00:00Z",
        assets:[{id:901, name:("knives-" + $tag + "-linux-x86_64.tar.gz")}, {id:902, name:"SHA256SUMS"}]}]' > "$CASE_DIR/github/other-releases.json"
    jq '.[0]' "$CASE_DIR/github/other-releases.json" > "$CASE_DIR/github/latest.json"
  elif [[ $(jq '. != null and .draft == false' "$CASE_DIR/github/release.json") == true ]]; then
    cp "$CASE_DIR/github/release.json" "$CASE_DIR/github/latest.json"
  fi
  export RUN_ID=12345 GITHUB_REPOSITORY=fixture/knives
  export ARTIFACT_DIR=artifacts RUNNER_TEMP="$CASE_DIR/scratch" GITHUB_OUTPUT="$CASE_DIR/GITHUB_OUTPUT"
  export PATH="$CASE_DIR/bin:$PATH" VERSION CASE_DIR
  : > "$GITHUB_OUTPUT"
  {
    printf 'source=%s\nrun=%s\nattempt=%s\nexpected_archive_sha256=%s\nexpected_tree=%s\n' "$SOURCE_SHA" "$RUN_ID" "$BUILD_ATTEMPT" "$fixture_archive_sha256" "$expected_tree"
    sha256sum artifacts/*.tar.gz artifacts/release.producer "$HELPER"
    cat artifacts/release.producer
    printf 'executable_sha256=%s\n' "$(hash "$CASE_DIR/build/$staging/bin/knives")"
    printf 'executable_version=%s\n' "$reported"
  } > "$CASE_DIR/identities"
  cp artifacts/release.producer "$CASE_DIR/producer.before"
  cp "$CASE_DIR/github/release.json" "$CASE_DIR/release.before.json"
  cp "$CASE_DIR/github/other-releases.json" "$CASE_DIR/other-releases.before.json"
  snapshot_latest before
  refs > "$CASE_DIR/refs.before"
  git show-ref --dereference | LC_ALL=C sort > "$CASE_DIR/local-refs.before"
  asset_map > "$CASE_DIR/assets.before"
  cp "$CASE_DIR/github/assets.json" "$CASE_DIR/assets.metadata.before.json"
  find "$CASE_DIR/github/bytes" -type f -print0 | LC_ALL=C sort -z | xargs -0 -r sha256sum > "$CASE_DIR/asset-bytes.before"
}

seed_asset() {
  local id=$1 name=$2 path=$3
  cp "$path" "$CASE_DIR/github/bytes/$id"
  jq --argjson id "$id" --arg name "$name" '. + [{id:$id, name:$name}]' "$CASE_DIR/github/assets.json" > "$CASE_DIR/github/next.json"
  mv "$CASE_DIR/github/next.json" "$CASE_DIR/github/assets.json"
}

invoke() {
  local phase=$1 rc=0
  printf 'bash %q %q\n' "$HELPER" "$phase" >> "$CASE_DIR/argv"
  bash "$HELPER" "$phase" > "$CASE_DIR/$phase.stdout" 2> "$CASE_DIR/$phase.stderr" || rc=$?
  printf '%s\n' "$rc" > "$CASE_DIR/$phase.rc"
  cat "$CASE_DIR/$phase.stdout" >> "$CASE_DIR/stdout"
  cat "$CASE_DIR/$phase.stderr" >> "$CASE_DIR/stderr"
  return "$rc"
}

run_actual() {
  local rc=0 gate
  if [[ ${ARCHIVED:-false} == true ]]; then
    printf 'bash %q\n' "$HELPER" >> "$CASE_DIR/argv"
    bash "$HELPER" > "$CASE_DIR/prepare.stdout" 2> "$CASE_DIR/prepare.stderr" || rc=$?
    printf '%s\n' "$rc" > "$CASE_DIR/prepare.rc"
    cat "$CASE_DIR/prepare.stdout" >> "$CASE_DIR/stdout"
    cat "$CASE_DIR/prepare.stderr" >> "$CASE_DIR/stderr"
    gate=$(sed -n 's/^released=//p' "$GITHUB_OUTPUT")
  else
    invoke prepare || rc=$?
    gate=$(sed -n 's/^publish=//p' "$GITHUB_OUTPUT" | sed -n '$p')
  fi
  if [[ $rc == 0 && "$gate" == true ]]; then
    printf 'attest %s %s\n' "$ARCHIVE" "$EXPECTED_ARCHIVE_SHA256" >> "$CASE_DIR/events"
    printf 'simulated successful actions/attest-build-provenance@v2\n' > "$CASE_DIR/attestation.bundle"
    export ATTESTATION_BUNDLE="$CASE_DIR/attestation.bundle"
    invoke publish || rc=$?
  fi
  printf '%s\n' "$rc" > "$CASE_DIR/rc"
  refs > "$CASE_DIR/refs.after"
  git show-ref --dereference | LC_ALL=C sort > "$CASE_DIR/local-refs.after"
  asset_map > "$CASE_DIR/assets.after"
  cp artifacts/release.producer "$CASE_DIR/producer.after"
  cat "$CASE_DIR/github/release.json" > "$CASE_DIR/release.after.json"
  cat "$CASE_DIR/github/assets.json" > "$CASE_DIR/release-assets.after.json"
  cp "$CASE_DIR/github/other-releases.json" "$CASE_DIR/other-releases.after.json"
  snapshot_latest after
  snapshot_by_tag
  {
    printf 'case=%s\nhelper_rc=%s\n' "$name" "$rc"
    printf 'refs_changed=%s\n' "$(if cmp -s "$CASE_DIR/refs.before" "$CASE_DIR/refs.after"; then echo false; else echo true; fi)"
    printf 'uploads=%s\n' "$(grep -c '^upload ' "$CASE_DIR/writes" || true)"
    printf 'latest_before=%s\nlatest_after=%s\n' \
      "$(jq -r '.tag_name // "none"' "$CASE_DIR/latest.before.stdout")" \
      "$(jq -r '.tag_name // "none"' "$CASE_DIR/latest.after.stdout")"
    cat "$GITHUB_OUTPUT"
  } > "$CASE_DIR/observed"
}

assert_unchanged() {
  check cmp -s "$CASE_DIR/refs.before" "$CASE_DIR/refs.after"
  check cmp -s "$CASE_DIR/assets.before" "$CASE_DIR/assets.after"
  check cmp -s "$CASE_DIR/latest.before.stdout" "$CASE_DIR/latest.after.stdout"
  check cmp -s "$CASE_DIR/latest.before.rc" "$CASE_DIR/latest.after.rc"
  check test ! -s "$CASE_DIR/writes"
}

# Shared oracles, each parameterised by case directory: the run-case driver and
# control_effect both call them.
# Exactly one release asset per expected name, holding the expected bytes.
assert_release_assets() {
  local dir=$1 name id expected
  for name in "$ARCHIVE" SHA256SUMS; do
    check test "$(jq --arg name "$name" '[.[] | select(.name == $name)] | length' "$dir/github/assets.json")" = 1
    id=$(jq -r --arg name "$name" '.[] | select(.name == $name) | .id' "$dir/github/assets.json")
    expected="$dir/expected.SHA256SUMS"
    [[ "$name" != "$ARCHIVE" ]] || expected="$dir/runner/artifacts/$ARCHIVE"
    check cmp -s "$expected" "$dir/github/bytes/$id"
  done
}

# Every seeded asset file still exists with its BEFORE digest.
assert_seeded_bytes() {
  local dir=$1 digest path
  while read -r digest path; do
    check test -f "$path"
    check test "$(hash "$path")" = "$digest"
  done < "$dir/asset-bytes.before"
}

# The newer published v7.2.4 (id 20) is latest before and after, unchanged.
assert_latest_kept() {
  local dir=$1 phase
  for phase in before after; do
    check test "$(cat "$dir/latest.$phase.rc")" = 0
    check jq -e '.id == 20 and .tag_name == "v7.2.4"' "$dir/latest.$phase.stdout"
  done
  check cmp -s "$dir/latest.before.stdout" "$dir/latest.after.stdout"
}

assert_published() {
  check test "$(cat "$CASE_DIR/rc")" = 0
  check test "$(jq '.draft' "$CASE_DIR/github/release.json")" = false
  # The published release keeps its tag, and the status-aware by-tag read that
  # release_by_tag makes returns it.
  check jq -e --arg tag "v$VERSION" '.id == 10 and .tag_name == $tag' "$CASE_DIR/github/release.json"
  check test "$(cat "$CASE_DIR/by-tag.after.rc")" = 0
  check test "$(cat "$CASE_DIR/by-tag.after.status")" = 200
  check jq -e --arg tag "v$VERSION" '.id == 10 and .tag_name == $tag and .draft == false' "$CASE_DIR/by-tag.after.json"
  if [[ "$1" == latest-older-* ]]; then
    assert_latest_kept "$CASE_DIR"
  else
    check test "$(cat "$CASE_DIR/latest.after.rc")" = 0
    check jq -e --arg tag "v$VERSION" '.id == 10 and .tag_name == $tag' "$CASE_DIR/latest.after.stdout"
  fi
  check cmp -s "$CASE_DIR/other-releases.before.json" "$CASE_DIR/other-releases.after.json"
  assert_release_assets "$CASE_DIR"
  # Existing matching assets retain both IDs and bytes; unrelated assets also
  # survive. The oracle reads the BEFORE snapshot, not a self-comparison.
  check jq -e --slurpfile before "$CASE_DIR/assets.metadata.before.json" \
    '. as $after | all($before[0][]; . as $old | any($after[]; .id == $old.id and .name == $old.name))' \
    "$CASE_DIR/github/assets.json"
  assert_seeded_bytes "$CASE_DIR"
  if [[ -s "$CASE_DIR/writes" ]]; then
    check test -s "$CASE_DIR/attestation.bundle"
    check awk '/^attest / { attested=1 } /^gh release (create|upload) / && !attested { exit 1 } /^gh api --method PATCH / && !attested { exit 1 }' "$CASE_DIR/events"
    check awk '/^publish / { published=1; next } /^upload / && published { exit 1 }' "$CASE_DIR/writes"
  fi
}

assert_case() {
  local name=$1 rc target parent tree batches uploads expected_uploads=2
  rc=$(cat "$CASE_DIR/rc")
  case "$name" in
    a-reject-tag|f-*|g-*|h-*|i-*|j|k-*|asset-*|digest-*)
      check test "$rc" -ne 0
      assert_unchanged
      check test ! -s "$CASE_DIR/attestation.bundle"
      case "$name" in
        i-*)
          check grep -Fq 'Checking producer binding:' "$CASE_DIR/stdout"
          check grep -Fq 'producer binding mismatch' "$CASE_DIR/stderr"
          check test ! -s "$CASE_DIR/executable.calls"
          ;;
        digest-*|h-filename-*) check test ! -s "$CASE_DIR/executable.calls" ;;
        h-executable-*) check file_has "$CASE_DIR/executable.calls" --version ;;
      esac
      if [[ "$name" == a-reject-tag ]]; then
        check grep -q "^refs/tags/v$VERSION " "$CASE_DIR/hook.updates"
        check test "$(grep -c '^BEGIN$' "$CASE_DIR/hook.batches")" = 1
        check test "$(grep -c ' refs/' "$CASE_DIR/hook.batches")" = 2
      fi
      ;;
    created-*)
      check test "$rc" -ne 0
      check cmp -s "$CASE_DIR/refs.before" "$CASE_DIR/refs.after"
      check test ! -s "$CASE_DIR/hook.batches"
      check jq -e '.id == 10 and .draft == true' "$CASE_DIR/github/release.json"
      check test "$(grep -c '^create ' "$CASE_DIR/writes")" = 1
      check test "$(grep -c '^upload ' "$CASE_DIR/writes")" = 2
      check test "$(grep -c '^publish ' "$CASE_DIR/writes" || true)" = 0
      check test -s "$CASE_DIR/attestation.bundle"
      check test "$(jq 'length' "$CASE_DIR/github/assets.json")" = 2
      assert_release_assets "$CASE_DIR"
      check cmp -s "$CASE_DIR/other-releases.before.json" "$CASE_DIR/other-releases.after.json"
      assert_seeded_bytes "$CASE_DIR"
      assert_latest_kept "$CASE_DIR"
      if [[ "$name" == created-still-absent ]]; then
        check grep -Fq 'created release could not be read' "$CASE_DIR/stderr"
      else
        check grep -Fq 'created release or asset read/validation failed' "$CASE_DIR/stderr"
      fi
      ;;
    l)
      check test "$rc" = 0
      check file_has "$GITHUB_OUTPUT" outcome=step-aside
      check file_has "$GITHUB_OUTPUT" publish=false
      assert_unchanged
      check test ! -s "$CASE_DIR/attestation.bundle"
      ;;
    *)
      assert_published "$name"
      target=$(git --git-dir="$CASE_DIR/remote.git" rev-parse "refs/tags/v$VERSION^{commit}")
      tree=$(git rev-parse "$target^{tree}")
      check test "$tree" = "$expected_tree"
      case "$name" in
        a-bump)
          check test "$(cat "$CASE_DIR/latest.before.rc")" = 0
          check jq -e '.id == 20 and .tag_name == "v7.2.2"' "$CASE_DIR/latest.before.stdout"
          parent=$(git show -s --format=%P "$target")
          check test "$parent" = "$SOURCE_SHA"
          check test "$(git --git-dir="$CASE_DIR/remote.git" rev-parse refs/heads/main)" = "$target"
          batches=$(grep -c '^BEGIN$' "$CASE_DIR/hook.batches")
          check test "$batches" = 1
          check test "$(grep -c ' refs/' "$CASE_DIR/hook.batches")" = 2
          check grep -q ' refs/heads/main$' "$CASE_DIR/hook.batches"
          check grep -q " refs/tags/v$VERSION$" "$CASE_DIR/hook.batches"
          ;;
        b)
          check test "$(cat "$CASE_DIR/latest.before.rc")" -ne 0
          check jq -e '. == null' "$CASE_DIR/latest.before.json"
          check test "$target" = "$SOURCE_SHA"
          check test "$(git --git-dir="$CASE_DIR/remote.git" rev-parse refs/heads/main)" = "$SOURCE_SHA"
          ;;
        *) check cmp -s "$CASE_DIR/refs.before" "$CASE_DIR/refs.after"; check test ! -s "$CASE_DIR/hook.batches" ;;
      esac
      case "$name" in
        e-*)
          case "$name" in *-both) expected_uploads=0 ;; *-none) expected_uploads=2 ;; *) expected_uploads=1 ;; esac
          uploads=$(grep -c '^upload ' "$CASE_DIR/writes" || true)
          check test "$uploads" = "$expected_uploads"
          case "$name" in
            *-archive) check test "$(grep -c "^upload $ARCHIVE$" "$CASE_DIR/writes" || true)" = 0 ;;
            *-sums) check test "$(grep -c '^upload SHA256SUMS$' "$CASE_DIR/writes" || true)" = 0 ;;
          esac
          if [[ "$name" == e-published-both ]]; then
            assert_unchanged
            check file_has "$GITHUB_OUTPUT" outcome=complete
            check file_has "$GITHUB_OUTPUT" publish=false
            check test ! -s "$CASE_DIR/attestation.bundle"
          fi
          ;;
        latest-older-*)
          uploads=$(grep -c '^upload ' "$CASE_DIR/writes" || true)
          case "$name" in
            latest-older-absent) check test "$uploads" = 2 ;;
            latest-older-draft|latest-older-published-missing)
              check test "$uploads" = 1
              check test "$(grep -c "^upload $ARCHIVE$" "$CASE_DIR/writes" || true)" = 0
              ;;
            latest-older-complete)
              assert_unchanged
              check file_has "$GITHUB_OUTPUT" outcome=complete
              check file_has "$GITHUB_OUTPUT" publish=false
              check test ! -s "$CASE_DIR/attestation.bundle"
              ;;
          esac
          ;;
      esac
      ;;
  esac
}

normal_cases=(a-bump a-reject-tag b c c-ahead d
  e-draft-none e-draft-archive e-draft-sums e-draft-both
  e-published-none e-published-archive e-published-sums e-published-both
  f-archive f-sums g-two-parents g-wrong-parent g-outside g-wrong-version g-source-wrong-version g-inside
  h-filename-no-tag h-filename-tag h-executable-no-tag h-executable-tag
  i-source-no-tag i-source-tag i-run-no-tag i-run-tag
  j k-no-tag k-tag k-list-error k-page-error l
  asset-list-error asset-download-error asset-page-error
  digest-no-tag digest-tag digest-bytes-no-tag digest-bytes-tag
  latest-older-absent latest-older-draft latest-older-published-missing latest-older-complete
  created-list-error created-still-absent)

if [[ ${1:-} == --run-case ]]; then
  name=$2 CASE_DIR=$3 HELPER=$4 ARCHIVED=${5:-false}
  export CASE_DIR HELPER ARCHIVED
  mkdir "$CASE_DIR"
  : > "$CASE_DIR/stdout"; : > "$CASE_DIR/stderr"; : > "$CASE_DIR/argv"
  setup_case "$name" > "$CASE_DIR/setup.stdout" 2> "$CASE_DIR/setup.stderr"
  run_actual
  assert_case "$name" > "$CASE_DIR/assertions.stdout" 2> "$CASE_DIR/assertions.stderr"
  printf 'PASS %s rc=%s refs_changed=%s uploads=%s\n' "$name" "$(cat "$CASE_DIR/rc")" \
    "$(if cmp -s "$CASE_DIR/refs.before" "$CASE_DIR/refs.after"; then echo false; else echo true; fi)" \
    "$(grep -c '^upload ' "$CASE_DIR/writes" || true)" > "$CASE_DIR/result"
  cat "$CASE_DIR/result"
  exit 0
fi

[[ $# -ge 1 && $# -le 2 ]] || fail 'usage: c-resume.sh EXISTING_EVIDENCE_DIRECTORY [normal|controls|CASE_NAME]'
root=$(realpath "$1")
[[ -d "$root" ]] || fail 'evidence directory must exist'
selection=${2:-all}
for tool in git bash jq tar gzip sha256sum awk sed sort cmp realpath; do command -v "$tool" >/dev/null || fail "missing prerequisite: $tool"; done
if [[ "$selection" == all || "$selection" == controls ]]; then
  command -v yq >/dev/null || fail 'missing prerequisite: yq'
fi
# A new batch name prevents overwriting durable evidence when normal/controls
# are run separately into the same upload directory.
batch=$(mktemp -d "$root/batch-$selection.XXXXXXXX")
mkdir "$batch/mutants"
printf 'case\tvariant\texpected\tassertion_rc\tresult\n' > "$batch/results.tsv"
sha256sum "$PRODUCTION" "$SELF" "$HERE/fixture-gh.sh" > "$batch/scripts.sha256"
failed=0

# A mutant must exhibit the SPECIFIED wrong effect, not merely fail an oracle
# through a syntax error, missing tool, or broken setup. These checks run after
# the normal case oracle and preserve their own stdout/stderr and status.
control_effect() {
  local variant=$1 dir=$2 rc
  rc=$(cat "$dir/rc")
  case "$variant" in
    archived)
      check test "$rc" = 0
      check file_has "$dir/GITHUB_OUTPUT" released=false
      check test ! -s "$dir/writes"
      check cmp -s "$dir/refs.before" "$dir/refs.after"
      ;;
    any-tag|ignore-producer|filename-only|failed-read-absent|two-pushes)
      check test "$rc" = 0
      check test "$(jq '.draft' "$dir/github/release.json")" = false
      check test -s "$dir/writes"
      check test -s "$dir/attestation.bundle"
      if [[ "$variant" == two-pushes ]]; then
        check test "$(grep -c '^BEGIN$' "$dir/hook.batches")" = 2
      fi
      ;;
    non-atomic|validate-late)
      check test "$rc" -ne 0
      if cmp -s "$dir/refs.before" "$dir/refs.after"; then fail 'mutant failed without its required remote ref change'; fi
      check test ! -s "$dir/writes"
      check cmp -s "$dir/assets.before" "$dir/assets.after"
      if [[ "$variant" == non-atomic ]]; then
        check grep -q "^refs/tags/v$VERSION " "$dir/hook.updates"
        if git --git-dir="$dir/remote.git" rev-parse --verify "refs/tags/v$VERSION" >/dev/null 2>&1; then fail 'rejected tag unexpectedly exists'; fi
      else
        check git --git-dir="$dir/remote.git" rev-parse --verify "refs/tags/v$VERSION"
      fi
      ;;
    default-latest)
      check test "$rc" = 0
      check test "$(jq '.draft' "$dir/github/release.json")" = false
      check test -s "$dir/attestation.bundle"
      check test "$(grep -c '^publish ' "$dir/writes")" = 1
      check test "$(cat "$dir/latest.before.rc")" = 0
      check test "$(cat "$dir/latest.after.rc")" = 0
      check jq -e '.id == 20 and .tag_name == "v7.2.4"' "$dir/latest.before.stdout"
      check jq -e --arg tag "v$VERSION" '.id == 10 and .tag_name == $tag' "$dir/latest.after.stdout"
      check cmp -s "$dir/refs.before" "$dir/refs.after"
      check cmp -s "$dir/other-releases.before.json" "$dir/other-releases.after.json"
      assert_seeded_bytes "$dir"
      assert_release_assets "$dir"
      ;;
    missing-tag-name)
      # GitHub's draft rule: the PATCH succeeds, but the release goes out as
      # untagged-*, GitHub adds that stray tag, and v$VERSION no longer names it.
      local stray released
      check test "$rc" = 0
      check test -s "$dir/attestation.bundle"
      check jq -e '.id == 10 and .draft == false and (.tag_name | startswith("untagged-"))' "$dir/github/release.json"
      stray=$(jq -r '.tag_name' "$dir/github/release.json")
      check test "$(grep -c "^publish $stray$" "$dir/writes")" = 1
      if grep -q ' refs/tags/untagged-' "$dir/refs.before"; then fail 'stray tag existed before publication'; fi
      check grep -q " refs/tags/$stray$" "$dir/refs.after"
      released=$(git --git-dir="$dir/remote.git" rev-parse --verify "refs/tags/v$VERSION^{commit}") || fail "v$VERSION is missing"
      check test "$(git --git-dir="$dir/remote.git" rev-parse --verify "refs/tags/$stray")" = "$released"
      check test "$(cat "$dir/by-tag.after.rc")" -ne 0
      check test "$(cat "$dir/by-tag.after.status")" = 404
      ;;
    *) fail "unknown control variant: $variant" ;;
  esac
}

run_one() {
  local name=$1 label=$2 helper=$3 expected=$4 archived=${5:-false} rc=0
  local dir="$batch/$label--$name"
  bash "$SELF" --run-case "$name" "$dir" "$helper" "$archived" > "$dir.driver.stdout" 2> "$dir.driver.stderr" || rc=$?
  local result=PASS effect_rc=0
  if [[ "$expected" == pass && $rc != 0 ]] || [[ "$expected" == fail && $rc == 0 ]]; then result=FAIL; failed=1; fi
  # A missing capture means setup failed, not a discriminated mutant.
  if [[ ! -f "$dir/rc" || ! -f "$dir/refs.after" || ! -f "$dir/assets.after" ]]; then result=FAIL; failed=1; fi
  if [[ "$expected" == fail && -f "$dir/rc" && -f "$dir/refs.after" && -f "$dir/assets.after" ]]; then
    (control_effect "$label" "$dir") > "$dir/control-effects.stdout" 2> "$dir/control-effects.stderr" || effect_rc=$?
    printf '%s\n' "$effect_rc" > "$dir/control-effects.rc"
    if [[ $effect_rc != 0 ]]; then result=FAIL; failed=1; fi
  fi
  if [[ -f "$dir/observed" ]]; then cp "$dir/observed" "$dir/result"; fi
  printf 'variant=%s\nexpected_assertion=%s\nassertion_rc=%s\nresult=%s\n' "$label" "$expected" "$rc" "$result" >> "$dir/result"
  printf '%s\t%s\t%s\t%s\t%s\n' "$name" "$label" "$expected" "$rc" "$result" >> "$batch/results.tsv"
  printf '%s %s/%s assertion_rc=%s expected=%s\n' "$result" "$label" "$name" "$rc" "$expected"
}

# Apply one sed edit to a mutant. An edit that leaves the helper unchanged fails
# the batch instead of running an unmutated copy as a control.
mutate() {
  local path=$1 expression=$2
  sed "$expression" "$path" > "$path.next"
  if cmp -s "$path" "$path.next"; then fail "mutant edit changed nothing: $expression"; fi
  mv "$path.next" "$path"
}

if [[ "$selection" != controls ]]; then
  found=false
  for name in "${normal_cases[@]}"; do
    if [[ "$selection" == all || "$selection" == normal || "$selection" == "$name" ]]; then
      found=true
      run_one "$name" head "$PRODUCTION" pass
    fi
  done
  [[ "$found" == true ]] || fail "unknown case: $selection"
fi

if [[ "$selection" == all || "$selection" == controls ]]; then
  # Pull the actual historical run block from Git with yq. Only its version
  # expression is substituted; running it on (c) must FAIL the publication oracle.
  repo=$(git -C "$HERE" rev-parse --show-toplevel)
  git -C "$repo" show "$OLD_COMMIT:.github/workflows/release.yml" > "$batch/old-release.yml"
  yq -r '.jobs.release.steps[] | select(.name == "Commit and tag") | .run' "$batch/old-release.yml" > "$batch/old-step.raw.sh"
  sed 's/${{ needs.version.outputs.version }}/7.2.3/g' "$batch/old-step.raw.sh" > "$batch/mutants/archived.sh"
  [[ -s "$batch/mutants/archived.sh" ]] || fail 'archived step extraction was empty'
  run_one c archived "$batch/mutants/archived.sh" fail true

  # Scratch-only code mutants override exactly the behavior named by Verification.
  # Generation is NOT the assertion: each is run against the same effect oracle
  # as the normal helper, on fresh repositories and independent gh state.
  for mutant in any-tag ignore-producer two-pushes non-atomic filename-only validate-late failed-read-absent default-latest missing-tag-name; do
    path="$batch/mutants/$mutant.sh"
    # Place overrides before the actual dispatch. No source-text pass/fail oracle.
    sed '$d' "$PRODUCTION" > "$path"
    case "$mutant" in
      any-tag)
        printf '\nvalidate_tag_identity() { :; }\n' >> "$path"
        cases=(g-two-parents g-wrong-parent g-outside g-wrong-version g-source-wrong-version g-inside) ;;
      ignore-producer)
        printf '\nvalidate_producer() { :; }\n' >> "$path"
        cases=(i-source-no-tag i-source-tag i-run-no-tag i-run-tag digest-no-tag digest-tag digest-bytes-no-tag digest-bytes-tag) ;;
      two-pushes)
        printf '\npush_release_refs() { git push origin "$target:refs/heads/main"; git push origin "refs/tags/$tag"; }\n' >> "$path"
        cases=(a-bump) ;;
      non-atomic)
        printf '\npush_release_refs() { git push origin "$target:refs/heads/main" "refs/tags/$tag"; }\n' >> "$path"
        cases=(a-reject-tag) ;;
      filename-only)
        printf '\nvalidate_executable() { :; }\n' >> "$path"
        cases=(h-executable-no-tag h-executable-tag) ;;
      validate-late)
        # Retain the real validator under another function name, then defer it
        # until AFTER the real tag push. All four no-tag variants must notice.
        printf '\neval "$(declare -f validate_artifact | sed '\''1s/validate_artifact/original_validate_artifact/'\'')"\n' >> "$path"
        printf 'validate_artifact() { :; }\npush_release_refs() { git push --atomic origin "$target:refs/heads/main" "refs/tags/$tag"; original_validate_artifact; }\n' >> "$path"
        cases=(h-filename-no-tag h-executable-no-tag i-source-no-tag i-run-no-tag) ;;
      failed-read-absent)
        printf '\neval "$(declare -f read_release | sed '\''1s/read_release/original_read_release/'\'')"\n' >> "$path"
        printf 'read_release() { original_read_release || { release_state=absent; missing_archive=true; missing_checksums=true; return 0; }; }\n' >> "$path"
        cases=(k-no-tag k-tag k-list-error k-page-error) ;;
      default-latest)
        mutate "$path" 's/-F draft=false -f make_latest=legacy/-F draft=false/'
        cases=(latest-older-absent latest-older-draft) ;;
      missing-tag-name)
        mutate "$path" 's/ -f tag_name="\$tag"//'
        cases=(b e-draft-none) ;;
    esac
    printf '\nmain "$@"\n' >> "$path"
    for name in "${cases[@]}"; do run_one "$name" "$mutant" "$path" fail; done
  done
fi
printf 'evidence=%s\n' "$batch"
printf 'fixture_exit=%s\n' "$failed" > "$batch/result"
exit "$failed"
