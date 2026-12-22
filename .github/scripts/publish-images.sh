#!/usr/bin/env bash
# Publishes the multi-arch images of one release. Called by .github/workflows/release.yml.
#
#   publish-images.sh versions <digest-dir>  create, verify and record the version tags
#   publish-images.sh channels               move `latest` and `<major>.<minor>` to them
#
# <digest-dir> holds one empty file per native build, named <image>_<sha256 hex>, for images
# already pushed by digest to GHCR_NAMESPACE. With DOCKERHUB_NAMESPACE set, the same manifests
# are copied there, so an image has one digest in both registries. `versions` writes
# orion2-manifest-digests.txt and orion2-manifest-metadata.json; `channels` reads the former.
set -euo pipefail

IMAGES=(orion-server orion-worker orion-buck2)
RECORD=orion2-manifest-digests.txt
METADATA=orion2-manifest-metadata.json

fail() {
  echo "publish-images: $*" >&2
  exit 1
}

[[ "${REF_NAME:-}" =~ ^v(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$ ]] || fail "REF_NAME must be v<major>.<minor>.<patch>"
VERSION="${REF_NAME#v}"
[[ "${GHCR_NAMESPACE:-}" =~ ^[^[:space:]@]+$ ]] || fail "GHCR_NAMESPACE is required"
NAMESPACES=("$GHCR_NAMESPACE")
if [[ -n "${DOCKERHUB_NAMESPACE:-}" ]]; then
  NAMESPACES+=("$DOCKERHUB_NAMESPACE")
fi

# The reference must resolve and offer exactly linux/amd64 and linux/arm64.
verify_platforms() {
  docker buildx imagetools inspect --raw "$1" | jq -e '
    [.manifests[] | select(.platform.os == "linux") | .platform.architecture] | sort == ["amd64", "arm64"]
  ' >/dev/null || fail "$1 is not a linux/amd64 + linux/arm64 manifest"
}

publish_versions() {
  local digests="$1" image namespace file name digest metadata sources
  metadata="$(mktemp)"
  : > "$RECORD"
  [[ "$(find "$digests" -type f | wc -l)" -eq $((2 * ${#IMAGES[@]})) ]] || fail "expected two digests per image in $digests"

  for image in "${IMAGES[@]}"; do
    sources=()
    for file in "$digests/${image}_"*; do
      name="${file##*/}"
      [[ "$name" =~ ^${image}_([0-9a-f]{64})$ ]] || fail "invalid digest file $name"
      sources+=("$GHCR_NAMESPACE/$image@sha256:${BASH_REMATCH[1]}")
    done
    [[ "${#sources[@]}" -eq 2 ]] || fail "expected two digests for $image, found ${#sources[@]}"

    for namespace in "${NAMESPACES[@]}"; do
      docker buildx imagetools create --metadata-file "$metadata" \
        --tag "$namespace/$image:$REF_NAME" --tag "$namespace/$image:$VERSION" "${sources[@]}"
      digest="$(jq -er '."containerimage.descriptor".digest | select(test("^sha256:[0-9a-f]{64}$"))' "$metadata")" \
        || fail "no manifest digest for $namespace/$image"
      verify_platforms "$namespace/$image@$digest"
      printf '%s\n' "$namespace/$image@$digest" | tee -a "$RECORD"
      # Later registries receive this exact manifest.
      sources=("$GHCR_NAMESPACE/$image@$digest")
    done
  done

  jq -n --arg repo "${GITHUB_REPOSITORY:-}" --arg ref "$REF_NAME" --arg head_sha "${GITHUB_SHA:-}" \
    --arg run_id "${GITHUB_RUN_ID:-}" --arg run_attempt "${GITHUB_RUN_ATTEMPT:-}" \
    '{repo: $repo, workflow: ".github/workflows/release.yml", ref: $ref,
      head_sha: $head_sha, run_id: $run_id, run_attempt: $run_attempt}' > "$METADATA"
  if [[ -n "${GITHUB_STEP_SUMMARY:-}" ]]; then
    cat "$RECORD" >> "$GITHUB_STEP_SUMMARY"
  fi
}

# A channel moves only when this release is the newest one it covers, so a patch for an
# older line never moves `latest` backwards.
move_channels() {
  local tags minor="${VERSION%.*}" channels=() immutable channel
  tags="$(git tag --list 'v*' | grep -E '^v(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$' | sort -V)"
  grep -Fxq "$REF_NAME" <<< "$tags" || fail "release tag $REF_NAME was not fetched"
  if [[ "$(grep -E "^v${minor//./\\.}\\." <<< "$tags" | tail -n 1)" == "$REF_NAME" ]]; then
    channels+=("$minor")
  fi
  if [[ "$(tail -n 1 <<< "$tags")" == "$REF_NAME" ]]; then
    channels+=(latest)
  fi
  [[ -s "$RECORD" ]] || fail "$RECORD is missing; run 'versions' first"
  while IFS= read -r immutable; do
    for channel in "${channels[@]+"${channels[@]}"}"; do
      docker buildx imagetools create --tag "${immutable%@*}:$channel" "$immutable"
    done
  done < "$RECORD"
  echo "channels moved to $REF_NAME: ${channels[*]:-none}"
}

case "${1:-}" in
  versions)
    [[ -d "${2:-}" ]] || fail "usage: publish-images.sh versions <digest-dir>"
    publish_versions "$2"
    ;;
  channels) move_channels ;;
  *) fail "usage: publish-images.sh versions <digest-dir> | channels" ;;
esac
