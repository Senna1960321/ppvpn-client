#!/usr/bin/env bash
# Uploads the update site, as release.yml's site job builds it, to the R2 bucket served at
# https://pkg.peakpassvpn.com, through R2's S3 API (the AWS CLI).
#
#   upload-site.sh <site dir>           upload
#   upload-site.sh --plan <site dir>    print what would be uploaded, in order; touches nothing
#   upload-site.sh --check <site dir>   with the bucket's keys, read only: the plan, the
#                                       immutable files checked against the bucket as an upload
#                                       would, the files an upload would overwrite, and the
#                                       retired linux/ objects it would delete; writes nothing
#                                       (the rehearsal runs it)
#
# The site is uploaded over what the bucket holds, while clients read it, so in an order in
# which every file a client can fetch names only files that are already there:
#
#   1  immutable: the macOS and Windows installers the Sparkle feeds fetch,
#      desktop/<channel>/<version>/<build>/<file>, and website Android APKs,
#      android/<channel>/<version>/<build>/<file>
#   5  the update feeds: desktop/<channel>/appcast-*.xml
#   6  the channel pointers, desktop/channels/*.json and android/*/latest.json,
#      which the release workflow and clients read
#
# Anything else is uploaded with tier 5. Historical desktop/ and android/
# objects already in the bucket stay where they are; any retired linux/
# objects (legacy Linux repository indexes, packages and pointers) are
# deleted after the upload completes.
#
# An immutable file is never replaced: one already in the bucket with other content (its
# x-amz-meta-sha256, which this script sets, or else its content) is refused, before
# anything is uploaded; one with the same content is left as it is. Cache-Control is
# "public, max-age=31536000, immutable" for tier 1 and "no-cache" for the rest.
#
# Environment (upload and --check):
#   R2_ACCOUNT_ID          the Cloudflare account: https://<id>.r2.cloudflarestorage.com
#   R2_BUCKET              the bucket
#   AWS_ACCESS_KEY_ID, AWS_SECRET_ACCESS_KEY   an R2 API token with write access to it
#   AWS_DEFAULT_REGION     auto
#   ALLOW_DOWNGRADE        true only for an explicit stable rollback
set -euo pipefail

die() { echo "upload-site: $*" >&2; exit 1; }

PLAN_ONLY=0 CHECK_ONLY=0
case "${1:-}" in
  --plan) PLAN_ONLY=1; shift ;;
  --check) CHECK_ONLY=1; shift ;;
esac
[[ $# -eq 1 ]] || die "usage: upload-site.sh [--plan|--check] <site dir>"
SITE="${1%/}"
[[ -d "$SITE" ]] || die "$SITE is not a directory"

IMMUTABLE_CACHE="public, max-age=31536000, immutable"
MUTABLE_CACHE="no-cache"

tier() {   # path relative to the site
  case "$1" in
    desktop/*/[0-9]*.[0-9]*.[0-9]*/[0-9]*/*|android/*/[0-9]*.[0-9]*.[0-9]*/[0-9]*/*) echo 1 ;;
    desktop/channels/*|android/*/latest.json) echo 6 ;;
    *) echo 5 ;;
  esac
}

content_type() {
  case "$1" in
    *.apk) echo "application/vnd.android.package-archive" ;;
    *.json) echo "application/json" ;;
    *.xml) echo "application/xml" ;;
    *.gz) echo "application/gzip" ;;
    *.xz) echo "application/x-xz" ;;
    *.zst) echo "application/zstd" ;;
    *.dmg) echo "application/x-apple-diskimage" ;;
    *.exe) echo "application/vnd.microsoft.portable-executable" ;;
    *) echo "application/octet-stream" ;;
  esac
}

# tier <tab> path, in upload order.
PLAN="$(mktemp)"
trap 'rm -f "$PLAN" "$PLAN.objects" "$PLAN.skip" "$PLAN.object" "$PLAN.linux" "$PLAN.page" "$PLAN.keys"' EXIT
(cd "$SITE" && find . -type f -print | sed 's#^\./##') | while IFS= read -r path; do
  [[ "$path" =~ ^[A-Za-z0-9._+~/-]+$ ]] || die "$path: unexpected characters in a path"
  printf '%s\t%s\n' "$(tier "$path")" "$path"
done | sort -t $'\t' -k1,1n -k2,2 >"$PLAN"
[[ -s "$PLAN" ]] || die "$SITE is empty"
grep -q $'^6\tdesktop/channels/stable.json$' "$PLAN" || die "$SITE has no desktop/channels/stable.json"

while IFS=$'\t' read -r t path; do
  cache="$MUTABLE_CACHE"
  [[ "$t" == 1 ]] && cache="$IMMUTABLE_CACHE"
  printf '%s  %-44s %s\n' "$t" "$cache" "$path"
done <"$PLAN"
[[ "$PLAN_ONLY" == 0 ]] || exit 0

: "${R2_ACCOUNT_ID:?R2_ACCOUNT_ID (the variable R2_ACCOUNT_ID) is not set}"
: "${R2_BUCKET:?R2_BUCKET (the variable PPVPN_PKG_R2_BUCKET) is not set}"
: "${AWS_ACCESS_KEY_ID:?AWS_ACCESS_KEY_ID (the secret PPVPN_PKG_R2_ACCESS_KEY_ID) is not set}"
: "${AWS_SECRET_ACCESS_KEY:?AWS_SECRET_ACCESS_KEY (the secret PPVPN_PKG_R2_SECRET_ACCESS_KEY) is not set}"
[[ "$R2_ACCOUNT_ID" =~ ^[0-9a-f]{32}$ ]] || die "R2_ACCOUNT_ID is not a 32-digit hex account id"
command -v aws >/dev/null 2>&1 || die "the AWS CLI is required"
command -v jq >/dev/null 2>&1 || die "jq is required"
s3api() { aws s3api --endpoint-url "https://$R2_ACCOUNT_ID.r2.cloudflarestorage.com" "$@"; }
sha256() { sha256sum "$1" | cut -d' ' -f1; }

list_linux() {
  : >"$PLAN.linux"
  local token=""
  while :; do
    local args=(list-objects-v2 --no-paginate --bucket "$R2_BUCKET" --prefix "linux/" --output json)
    [[ -z "$token" ]] || args+=(--continuation-token "$token")
    s3api "${args[@]}" >"$PLAN.page" || die "cannot list linux/ in bucket $R2_BUCKET"
    jq -r '(.Contents // [])[] | .Key' "$PLAN.page" >"$PLAN.keys" \
      || die "cannot parse linux/ listing from bucket $R2_BUCKET"
    local key
    while IFS= read -r key; do
      [[ -n "$key" ]] || continue
      [[ "$key" == linux/* ]] || die "refusing to delete non-linux key: $key"
      printf '%s\n' "$key" >>"$PLAN.linux"
    done <"$PLAN.keys"
    local truncated
    truncated="$(jq -r 'if .IsTruncated == true then "true" else "false" end' "$PLAN.page")" \
      || die "cannot parse linux/ listing from bucket $R2_BUCKET"
    [[ "$truncated" == "true" ]] || break
    token="$(jq -r '.NextContinuationToken // empty' "$PLAN.page")"
    [[ -n "$token" ]] || die "truncated listing of linux/ in bucket $R2_BUCKET has no NextContinuationToken"
  done
}

# --- 1. the immutable files already in the bucket: the same, or refused -------------------
# One listing of each prefix, rather than a request per file. A listing that fails (no
# access) stops the run: nothing is uploaded blind.
for prefix in desktop/ android/; do
  listing=$(s3api list-objects-v2 --bucket "$R2_BUCKET" --prefix "$prefix" --query 'Contents[].Key' --output text) \
    || die "cannot list $prefix in bucket $R2_BUCKET"
  printf '%s\n' "$listing" | tr '\t' '\n' | grep -v '^None$' || true
done >"$PLAN.objects"
s3api head-bucket --bucket "$R2_BUCKET" >/dev/null || die "cannot read the bucket $R2_BUCKET"
# A retry can deploy an old artifact after a newer release. Check each live
# object the artifact would move, even if another pointer is still missing.
while IFS=$'\t' read -r _ path; do
  case "$path" in
    desktop/channels/stable.json|desktop/stable/appcast-*.xml|desktop/dev/appcast-*.xml|android/stable/latest.json) ;;
    *) continue ;;
  esac
  grep -qxF "$path" "$PLAN.objects" || continue
  s3api get-object --bucket "$R2_BUCKET" --key "$path" "$PLAN.object" >/dev/null
  python3 "$(dirname "$0")/check_deployment.py" "$path" "$SITE/$path" "$PLAN.object"
done <"$PLAN"

: >"$PLAN.skip"
while IFS=$'\t' read -r t path; do
  [[ "$t" == 1 ]] || continue
  grep -qxF "$path" "$PLAN.objects" || continue
  want="$(sha256 "$SITE/$path")"
  have="$(s3api head-object --bucket "$R2_BUCKET" --key "$path" --query 'Metadata.sha256' --output text)"
  if [[ "$have" == None || -z "$have" ]]; then
    # Uploaded some other way: compare the content itself.
    s3api get-object --bucket "$R2_BUCKET" --key "$path" "$PLAN.object" >/dev/null
    have="$(sha256 "$PLAN.object")"
    rm -f "$PLAN.object"
  fi
  [[ "$have" == "$want" ]] || die "$path is in the bucket with other content (sha256 $have, not $want): an immutable file is never replaced"
  printf '%s\n' "$path" >>"$PLAN.skip"
done <"$PLAN"

if [[ "$CHECK_ONLY" == 1 ]]; then
  list_linux
  echo "bucket $R2_BUCKET: $(wc -l <"$PLAN.objects" | tr -d ' ') objects under desktop/ and android/"
  echo "immutable files already there with the same content: $(wc -l <"$PLAN.skip" | tr -d ' ')"
  while IFS=$'\t' read -r t path; do
    [[ "$t" != 1 ]] && grep -qxF "$path" "$PLAN.objects" && echo "would overwrite  $path"
  done <"$PLAN" || true
  echo "would delete $(wc -l <"$PLAN.linux" | tr -d ' ') retired linux/ objects"
  echo "check only: wrote nothing"
  exit 0
fi

# --- 2. the upload, in order -----------------------------------------------------------------
uploaded=0 kept=0
while IFS=$'\t' read -r t path; do
  if grep -qxF "$path" "$PLAN.skip"; then
    echo "keep    $path"
    kept=$((kept + 1))
    continue
  fi
  cache="$MUTABLE_CACHE"
  [[ "$t" == 1 ]] && cache="$IMMUTABLE_CACHE"
  s3api put-object --bucket "$R2_BUCKET" --key "$path" --body "$SITE/$path" \
    --content-type "$(content_type "$path")" --cache-control "$cache" \
    --metadata "sha256=$(sha256 "$SITE/$path")" >/dev/null
  echo "upload  $path"
  uploaded=$((uploaded + 1))
done <"$PLAN"

# --- 3. purge retired linux/ objects ---------------------------------------------------------
list_linux
deleted=0
while IFS= read -r key; do
  [[ -n "$key" ]] || continue
  [[ "$key" == linux/* ]] || die "refusing to delete non-linux key: $key"
  s3api delete-object --bucket "$R2_BUCKET" --key "$key" >/dev/null
  echo "delete  $key"
  deleted=$((deleted + 1))
done <"$PLAN.linux"
echo "uploaded $uploaded files to $R2_BUCKET, kept $kept already there, deleted $deleted retired linux/ objects"
