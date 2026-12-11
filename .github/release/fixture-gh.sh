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

if [[ ${1:-} == api ]]; then
  shift
  include=false paginate=false slurp=false endpoint=''
  while [[ $# != 0 ]]; do
    case "$1" in
      --include) include=true; shift ;;
      --paginate) paginate=true; shift ;;
      --slurp) slurp=true; shift ;;
      -H) [[ "$2" == 'Accept: application/octet-stream' ]] || error 'unexpected header'; shift 2 ;;
      repos/*) endpoint=$1; shift ;;
      *) error "unexpected api argument: $1" ;;
    esac
  done
  case "$endpoint" in
    */releases/tags/*)
      [[ "$include" == true ]] || error 'expected status-aware release read'
      if [[ -e "$state/read-error" ]]; then
        printf 'HTTP/2.0 503 Service Unavailable\r\nContent-Type: application/json\r\n\r\n{"message":"unavailable"}\n'
        error 'gh: Service Unavailable (HTTP 503)'
      fi
      if [[ $(jq 'type == "object" and .draft == false' "$state/release.json") == true ]]; then
        printf 'HTTP/2.0 200 OK\r\nContent-Type: application/json\r\n\r\n'
        cat "$state/release.json"
      else
        printf 'HTTP/2.0 404 Not Found\r\nContent-Type: application/json\r\n\r\n{"message":"Not Found"}\n'
        error 'gh: Not Found (HTTP 404)'
      fi
      ;;
    */releases\?per_page=100)
      if [[ -e "$state/list-error" ]]; then error 'gh: release listing unavailable (HTTP 502)'; fi
      # Return real page-shaped data. Targets on page two disappear if callers
      # omit --paginate; an error on a later page cannot become absence.
      if [[ -e "$state/release-page-two" ]]; then
        jq -n '[range(100) | {id: (. + 100), tag_name: ("unrelated-" + tostring), draft: false}]' > "$state/page-one.json"
      else
        printf '[]\n' > "$state/page-one.json"
      fi
      if [[ "$paginate" == true && "$slurp" == true ]]; then
        [[ ! -e "$state/page-error" ]] || error 'gh: page two unavailable (HTTP 500)'
        jq -s '.[0] as $page | .[1] as $release | if ($page | length) == 100 then [$page, (if $release == null then [] else [$release] end)] else [(if $release == null then [] else [$release] end)] end' "$state/page-one.json" "$state/release.json"
      else
        if [[ -e "$state/release-page-two" ]]; then cat "$state/page-one.json"; else jq 'if . == null then [] else [.] end' "$state/release.json"; fi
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
    --draft=false) draft=false; shift ;;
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
    jq -n --arg tag "$tag" '{id: 10, tag_name: $tag, draft: true}' > "$state/release.json"
    printf 'create %s draft\n' "$tag" >> "$CASE_DIR/writes"
    add_assets "${files[@]}"
    ;;
  upload)
    find_release
    add_assets "${files[@]}"
    ;;
  edit)
    find_release
    [[ "$draft" == false ]] || error 'expected final draft publication'
    jq '.draft = false' "$state/release.json" > "$state/next.json"
    json_update release.json
    printf 'publish %s\n' "$tag" >> "$CASE_DIR/writes"
    ;;
  *) error "unexpected release command: $action" ;;
esac
