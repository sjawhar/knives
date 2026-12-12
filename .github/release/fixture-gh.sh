#!/usr/bin/env bash
# Local-only gh stand-in for c-resume.sh. Unrecognised calls fail closed.
set -euo pipefail
: "${CASE_DIR:?}"
state="$CASE_DIR/github"
{
  printf 'gh'
  printf ' %q' "$@"
  printf '\n'
} >> "$CASE_DIR/gh.calls"
printf 'gh' >> "$CASE_DIR/events"
printf ' %q' "$@" >> "$CASE_DIR/events"
printf '\n' >> "$CASE_DIR/events"

error() { printf '%s\n' "$*" >&2; exit 1; }
json_update() { mv "$state/next.json" "$state/$1"; }
find_release() {
  [[ $(jq -r '.tag_name // ""' "$state/release.json") == "$tag" ]] || error 'release not found'
}
add_assets() {
  local path name id
  for path in "$@"; do
    name=${path##*/}
    [[ $(jq --arg name "$name" '[.[] | select(.name == $name)] | length' "$state/assets.json") == 0 ]] || error 'asset already exists (replacement refused)'
    id=$(jq '([.[].id] | max // 1000) + 1' "$state/assets.json")
    cp "$path" "$state/bytes/$id"
    jq --arg name "$name" --argjson id "$id" '. + [{id: $id, name: $name}]' "$state/assets.json" > "$state/next.json"
    json_update assets.json
    printf 'upload %s\n' "$name" >> "$CASE_DIR/writes"
  done
}

# GitHub's draft rule: a publishing PATCH that omits tag_name drops the draft's
# tag, so the release goes out as untagged-<id> and GitHub creates that tag from
# the release's target_commitish (the default branch). The stub uses the release
# tag's commit, which is main's head in the cases that reach this rule. A
# different tag_name would retag the release: refused.
publish_release() {
  local current_tag released_commit
  [[ $(jq '.draft' "$state/release.json") == true ]] || error 'expected draft publication'
  current_tag=$(jq -r '.tag_name' "$state/release.json")
  if [[ "$tag_name_supplied" == true ]]; then
    [[ "$tag_name" == "$current_tag" ]] || error 'publication tag differs from release tag'
  else
    released_commit=$(git --git-dir="$CASE_DIR/remote.git" rev-parse --verify "refs/tags/$current_tag^{commit}") || error 'release tag missing'
    tag_name="untagged-$(jq -r '.id' "$state/release.json")"
    git --git-dir="$CASE_DIR/remote.git" update-ref "refs/tags/$tag_name" "$released_commit" ''
  fi
  jq --arg tag "$tag_name" '.tag_name = $tag | .draft = false | .published_at = "2026-01-04T00:00:00Z"' "$state/release.json" > "$state/next.json"
  json_update release.json
  case "$make_latest" in
    true) cp "$state/release.json" "$state/latest.json" ;;
    false) ;;
    legacy)
      # Non-semver names such as untagged-<id> sort as version 0.
      jq -s '[.[0], .[1][]] | map(select(. != null and .draft == false and .prerelease != true)) |
        sort_by([.created_at, (.tag_name | ltrimstr("v") | split(".") | map(tonumber? // 0))]) |
        last // null' "$state/release.json" "$state/other-releases.json" > "$state/latest.json"
      ;;
  esac
  printf 'publish %s\n' "$tag_name" >> "$CASE_DIR/writes"
}

if [[ ${1:-} == api ]]; then
  shift
  include=false paginate=false slurp=false endpoint='' method=GET draft='' make_latest=true tag_name='' tag_name_supplied=false
  while [[ $# != 0 ]]; do
    case "$1" in
      --include) include=true; shift ;;
      --paginate) paginate=true; shift ;;
      --slurp) slurp=true; shift ;;
      --method) method=$2; shift 2 ;;
      -F) [[ "$2" == draft=false ]] || error "unexpected typed field: $2"; draft=false; shift 2 ;;
      -f)
        case "$2" in
          make_latest=true|make_latest=false|make_latest=legacy) make_latest=${2#*=} ;;
          tag_name=*) tag_name=${2#*=}; tag_name_supplied=true ;;
          *) error "unexpected field: $2" ;;
        esac
        shift 2
        ;;
      -H) [[ "$2" == 'Accept: application/octet-stream' ]] || error 'unexpected header'; shift 2 ;;
      repos/*) endpoint=$1; shift ;;
      *) error "unexpected api argument: $1" ;;
    esac
  done
  case "$endpoint" in
    */releases/latest)
      [[ "$method" == GET && "$include" == false ]] || error 'expected plain latest read'
      if [[ $(jq 'type' "$state/latest.json") == '"object"' ]]; then
        cat "$state/latest.json"
      else
        printf '{"message":"Not Found"}\n'
        error 'gh: Not Found (HTTP 404)'
      fi
      ;;
    */releases/tags/*)
      [[ "$include" == true ]] || error 'expected status-aware release read'
      if [[ -e "$state/read-error-once" ]]; then
        rm -f -- "$state/read-error-once"
        printf 'HTTP/2.0 503 Service Unavailable\r\nContent-Type: application/json\r\n\r\n{"message":"unavailable"}\n'
        error 'gh: Service Unavailable (HTTP 503)'
      fi
      if [[ $(jq --arg tag "${endpoint##*/}" 'type == "object" and .draft == false and .tag_name == $tag' "$state/release.json") == true ]]; then
        printf 'HTTP/2.0 200 OK\r\nContent-Type: application/json\r\n\r\n'
        cat "$state/release.json"
      else
        printf 'HTTP/2.0 404 Not Found\r\nContent-Type: application/json\r\n\r\n{"message":"Not Found"}\n'
        error 'gh: Not Found (HTTP 404)'
      fi
      ;;
    */releases\?per_page=100)
      if [[ -e "$state/list-error" || -e "$state/list-error-once" ]]; then
        rm -f -- "$state/list-error-once"
        error 'gh: release listing unavailable (HTTP 502)'
      fi
      # Return real page-shaped data. Targets on page two disappear if callers
      # omit --paginate; an error on a later page cannot become absence.
      if [[ -e "$state/release-page-two" ]]; then
        jq -n '[range(100) | {id: (. + 100), tag_name: ("unrelated-" + tostring), draft: false}]' > "$state/page-one.json"
      else
        printf '[]\n' > "$state/page-one.json"
      fi
      if [[ -e "$state/hidden-release" ]]; then
        cp "$state/other-releases.json" "$state/release-list.json"
      else
        jq -s '([.[0]] | map(select(. != null))) + .[1]' "$state/release.json" "$state/other-releases.json" > "$state/release-list.json"
      fi
      if [[ "$paginate" == true && "$slurp" == true ]]; then
        if [[ -e "$state/page-error-once" ]]; then
          rm -f -- "$state/page-error-once"
          error 'gh: page two unavailable (HTTP 500)'
        fi
        jq -s '.[0] as $page | .[1] as $releases | if ($page | length) == 100 then [$page, $releases] else [$releases] end' "$state/page-one.json" "$state/release-list.json"
      else
        if [[ -e "$state/release-page-two" ]]; then cat "$state/page-one.json"; else cat "$state/release-list.json"; fi
      fi
      ;;
    */releases/*/assets\?per_page=100)
      [[ ! -e "$state/assets-error" ]] || error 'gh: asset listing unavailable (HTTP 500)'
      if [[ "$paginate" == true && "$slurp" == true ]]; then
        [[ ! -e "$state/asset-page-error" ]] || error 'gh: asset page two unavailable (HTTP 500)'
        jq '[.[0:100], .[100:]]' "$state/assets.json"
      else
        jq '.[0:100]' "$state/assets.json"
      fi
      ;;
    */releases/assets/*)
      id=${endpoint##*/}
      [[ ! -e "$state/download-error" ]] || error 'gh: download unavailable (HTTP 500)'
      [[ -f "$state/bytes/$id" ]] || error 'gh: asset not found (HTTP 404)'
      cat "$state/bytes/$id"
      ;;
    */releases/*)
      id=${endpoint##*/}
      [[ "$method" == PATCH && "$draft" == false && "$id" =~ ^[0-9]+$ ]] || error 'expected final draft publication by ID'
      [[ $(jq -r '.id' "$state/release.json") == "$id" ]] || error 'release ID not found'
      [[ -s "$CASE_DIR/attestation.bundle" ]] || error 'write before required attestation'
      publish_release
      cat "$state/release.json"
      ;;
    *) error "unexpected endpoint: $endpoint" ;;
  esac
  exit 0
fi

[[ ${1:-} == release ]] || error 'only api and release are supported'
action=$2
tag=$3
shift 3
files=() draft='' verify=false
while [[ $# != 0 ]]; do
  case "$1" in
    --repo|--title) shift 2 ;;
    --generate-notes) shift ;;
    --verify-tag) verify=true; shift ;;
    --draft) draft=true; shift ;;
    --*) error "unexpected release option: $1" ;;
    *) files+=("$1"); shift ;;
  esac
done
# Every publication write must follow successful simulated workflow attestation.
[[ -s "$CASE_DIR/attestation.bundle" ]] || error 'write before required attestation'
case "$action" in
  create)
    [[ $(jq 'type' "$state/release.json") == '"null"' ]] || error 'release already exists'
    [[ "$verify" == true && "$draft" == true ]] || error 'create must verify tag and remain draft until uploaded'
    git --git-dir="$CASE_DIR/remote.git" rev-parse --verify "refs/tags/$tag" >/dev/null || error 'tag missing'
    created_at=$(git --git-dir="$CASE_DIR/remote.git" show -s --format=%cI "refs/tags/$tag^{commit}")
    jq -n --arg tag "$tag" --arg created "$created_at" \
      '{id: 10, tag_name: $tag, draft: true, prerelease: false, created_at: $created, published_at: null}' > "$state/release.json"
    printf 'create %s draft\n' "$tag" >> "$CASE_DIR/writes"
    add_assets "${files[@]}"
    if [[ -e "$state/list-after-create-error" ]]; then : > "$state/list-error"; fi
    ;;
  upload)
    find_release
    add_assets "${files[@]}"
    ;;
  *) error "unexpected release command: $action" ;;
esac
