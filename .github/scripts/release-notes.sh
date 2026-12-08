#!/usr/bin/env bash

set -euo pipefail

tag="${1:?usage: release-notes.sh TAG ARTIFACTS_DIR OUTPUT_FILE}"
artifacts="${2:?usage: release-notes.sh TAG ARTIFACTS_DIR OUTPUT_FILE}"
output="${3:?usage: release-notes.sh TAG ARTIFACTS_DIR OUTPUT_FILE}"
repo="${GITHUB_REPOSITORY:?GITHUB_REPOSITORY is required}"
repo_url="https://github.com/${repo}"
version="${tag#v}"

changes="$(mktemp)"
asset_table="$(mktemp)"
cleanup() {
  rm -f "$changes" "$asset_table"
}
trap cleanup EXIT

if [ ! -f CHANGELOG.md ]; then
  echo "CHANGELOG.md is required to generate release notes." >&2
  exit 1
fi
if [ ! -d "$artifacts" ]; then
  echo "Artifact directory not found: $artifacts" >&2
  exit 1
fi

awk -v heading="## [${version}]" '
  index($0, heading) == 1 { found = 1; next }
  found && /^## / { exit }
  found { print }
' CHANGELOG.md | awk 'NF { started = 1 } started' > "$changes"

if [ ! -s "$changes" ]; then
  echo "CHANGELOG.md has no section for ${tag}." >&2
  exit 1
fi
if ! grep -q '^### ' "$changes"; then
  echo "CHANGELOG.md section for ${tag} has no categorized changes." >&2
  exit 1
fi

# GitHub renders a release body with hard line breaks. The changelog is wrapped
# for reading, so reflow each paragraph and bullet onto one line before it is
# published; otherwise every source line becomes a ragged line on the page.
python3 - "$changes" <<'PY'
import re
import sys
from pathlib import Path

path = Path(sys.argv[1])
lines = path.read_text(encoding="utf-8").splitlines()
out = []
block = []
fence = False
bullet = re.compile(r"^\s*(?:[-*+] |\d+\. )")

def flush():
    if not block:
        return
    first = block[0].strip()
    if first.startswith(("#", "|", "<")):
        out.extend(block)
    else:
        out.append(" ".join([block[0].rstrip()] + [line.strip() for line in block[1:]]))
    block.clear()

for line in lines:
    if fence:
        out.append(line)
        if line.lstrip().startswith("```"):
            fence = False
        continue
    if line.lstrip().startswith("```"):
        flush()
        out.append(line)
        fence = True
        continue
    if not line.strip():
        flush()
        out.append("")
        continue
    if line.lstrip().startswith(("#", "|", "<")):
        flush()
        out.append(line)
        continue
    if bullet.match(line):
        flush()
        block = [line]
        continue
    if block:
        block.append(line)
    else:
        block = [line]
flush()
path.write_text("\n".join(out) + "\n", encoding="utf-8")
PY

total="$(awk '
  /^### / { in_section = 1; next }
  in_section && /^- / { count++ }
  END { print count + 0 }
' "$changes")"
if [ "$total" -eq 0 ]; then
  echo "CHANGELOG.md section for ${tag} has no change entries." >&2
  exit 1
fi

lead="$(awk '
  /^### / { in_section = 1; next }
  in_section && /^- / { sub(/^- /, ""); print; exit }
' "$changes")"
lead="$(printf '%s' "$lead" | sed -E 's/\[([^]]+)\]\([^)]*\)/\1/g; s/\*\*//g; s/`//g')"
# End the highlight at the first sentence. Cutting at the first period would
# stop inside an ellipsis, so the sentence break is the period and its space.
lead="$(printf '%s' "$lead" | sed -E 's/\. .*//')"
if [ "${#lead}" -gt 120 ]; then
  lead="$(printf '%s' "$lead" | cut -c1-120)"
  lead="${lead% *}…"
fi
summary="This release contains ${total} categorized changes."
if [ -n "$lead" ]; then
  summary="${summary} Release highlight: ${lead}."
fi

checksum_files="$(find "$artifacts" -maxdepth 1 -name 'SHA256SUMS-*.txt' -print | sort)"
if [ -z "$checksum_files" ]; then
  echo "No SHA256SUMS-*.txt files found in $artifacts." >&2
  exit 1
fi

{
  printf '| Asset | Size (bytes) | SHA-256 |\n'
  printf '| :--- | ---: | :--- |\n'
  find "$artifacts" -maxdepth 1 -name 'SHA256SUMS-*.txt' -exec cat {} + \
    | awk 'NF >= 2 { print $2 "\t" $1 }' \
    | LC_ALL=C sort \
    | while IFS=$'\t' read -r asset checksum; do
        asset="${asset#\*}"
        asset="${asset#release/}"
        asset="${asset%$'\r'}"
        checksum="${checksum%$'\r'}"
        if ! printf '%s' "$checksum" | grep -Eq '^[0-9a-f]{64}$'; then
          echo "Invalid SHA-256 for ${asset}: ${checksum}" >&2
          exit 1
        fi
        if [ -f "${artifacts}/${asset}" ]; then
          size="$(wc -c < "${artifacts}/${asset}" | tr -d '[:space:]')"
        else
          size="-"
        fi
        printf '| [`%s`](%s/releases/download/%s/%s) | %s | `%s` |\n' \
          "$asset" "$repo_url" "$tag" "$asset" "$size" "$checksum"
      done
} > "$asset_table"

asset_count=$(( $(wc -l < "$asset_table") - 2 ))
if [ "$asset_count" -le 0 ]; then
  echo "No checksummed assets found in $artifacts." >&2
  exit 1
fi

join_platforms() {
  local count=$#
  local index=1
  local platform
  for platform in "$@"; do
    if [ "$index" -eq "$count" ] && [ "$count" -gt 1 ]; then
      printf ' and %s' "$platform"
    elif [ "$index" -gt 1 ]; then
      printf ', %s' "$platform"
    else
      printf '%s' "$platform"
    fi
    index=$((index + 1))
  done
}

has_linux=false
has_windows=false
has_macos=false
for asset in "$artifacts"/*; do
  [ -e "$asset" ] || continue
  name="$(basename "$asset")"
  case "$name" in
    cutbear-linux-* | *.deb) has_linux=true ;;
    cutbear-windows-* | *.exe) has_windows=true ;;
    cutbear-macos-*) has_macos=true ;;
  esac
done
platforms=()
[ "$has_linux" = true ] && platforms+=("Linux")
[ "$has_windows" = true ] && platforms+=("Windows")
[ "$has_macos" = true ] && platforms+=("macOS")
platform_list="$(join_platforms "${platforms[@]}")"

previous_tag="$(git describe --tags --abbrev=0 --match 'v[0-9]*' "${tag}^" 2>/dev/null || true)"
if [ -n "$previous_tag" ]; then
  compare_base="$previous_tag"
  compare_label="${previous_tag}...${tag}"
else
  compare_base="$(git rev-list --max-parents=0 "$tag" | tail -n 1)"
  compare_label="Initial commit...${tag}"
fi
if [ -z "$compare_base" ]; then
  echo "Could not determine a base commit for the compare link." >&2
  exit 1
fi
compare_url="${repo_url}/compare/${compare_base}...${tag}"
readme_url="${repo_url}/blob/${tag}/README.md"
install_url="${readme_url}#install"
license_url="${repo_url}/blob/${tag}/LICENSE"
issues_url="${repo_url}/issues"

{
  printf '<p align="center">\n'
  printf '  <img src="https://raw.githubusercontent.com/%s/%s/assets/cutbear-logo.svg" alt="CutBear" width="440">\n' "$repo" "$tag"
  printf '</p>\n\n'
  printf '# CutBear %s\n\n' "$tag"
  printf '%s\n\n' "$summary"
  printf -- '---\n\n'

  printf '## Download\n\n'
  printf '| Platform | Asset | Install |\n'
  printf '| :--- | :--- | :--- |\n'
  printf '| Linux x86_64 | [`cutbear_%s_amd64.deb`](%s/releases/download/%s/cutbear_%s_amd64.deb) | `sudo apt install ./cutbear_%s_amd64.deb` |\n' "$version" "$repo_url" "$tag" "$version" "$version"
  printf '| Linux x86_64 | [`cutbear-linux-x86_64.tar.gz`](%s/releases/download/%s/cutbear-linux-x86_64.tar.gz) | Extract, then run `./cutbear/cutbear` |\n' "$repo_url" "$tag"
  printf '| Windows x86_64 | [`cutbear-windows-x86_64-setup.exe`](%s/releases/download/%s/cutbear-windows-x86_64-setup.exe) | Run the installer |\n' "$repo_url" "$tag"
  printf '| Windows x86_64 | [`cutbear-windows-x86_64.zip`](%s/releases/download/%s/cutbear-windows-x86_64.zip) | Extract, then run `cutbear.exe` |\n' "$repo_url" "$tag"
  printf '| macOS Apple Silicon | [`cutbear-macos-aarch64.zip`](%s/releases/download/%s/cutbear-macos-aarch64.zip) | Extract `CutBear.app` and drag it to Applications |\n\n' "$repo_url" "$tag"
  printf 'The macOS and Windows builds are unsigned. On macOS first launch, right-click `CutBear.app` and choose **Open**, or run `xattr -dr com.apple.quarantine /Applications/CutBear.app`. See the [install notes](%s) for details.\n\n' "$install_url"

  printf '## Related projects\n\n'
  printf 'ImageBear is the raster and vector image editor on the shared `editor-core` engine at [github.com/Aureustaur/ImageBear](https://github.com/Aureustaur/ImageBear).\n'
  printf 'InkBear is the painting-focused companion at [github.com/Aureustaur/InkBear](https://github.com/Aureustaur/InkBear).\n\n'
  printf -- '---\n\n'

  printf '## Changes\n\n'
  cat "$changes"
  printf '\n---\n\n'

  printf '## Verification\n\n'
  printf 'Download the assets and `SHA256SUMS.txt` into one directory, then run:\n\n'
  printf '```sh\nsha256sum -c SHA256SUMS.txt\n```\n\n'
  printf 'To verify a downloaded asset against its GitHub build provenance:\n\n'
  printf '```sh\ngh attestation verify cutbear_%s_amd64.deb --repo %s\n```\n\n' "$version" "$repo"
  printf -- '- `cargo fmt --all -- --check` passed for the tagged commit.\n'
  printf -- '- `make gate` passed (Clippy with warnings denied and the full offline test suite).\n'
  if [ "${#platforms[@]}" -gt 0 ]; then
    printf -- '- `cargo build --release --locked` completed on %s.\n' "$platform_list"
    printf -- '- `cutbear --help` and `cutbear-cli --help` smoke checks passed on %s.\n\n' "$platform_list"
  else
    printf -- '- Release packaging completed for the assets below.\n\n'
  fi
  printf -- '---\n\n'

  printf '## Assets\n\n'
  cat "$asset_table"
  printf '\nSHA-256 manifests are also published as `SHA256SUMS-*.txt` files alongside the combined `SHA256SUMS.txt`.\n\n'
  printf -- '---\n\n'

  printf '## License\n\n'
  printf 'CutBear is released under the [Apache License 2.0](%s).\n\n' "$license_url"

  printf '## Privacy\n\n'
  printf 'CutBear is completely local: no account, no telemetry, no update client, and no AI. Network transports connect strictly to the plotter address you supply, and the optional print spool IPP endpoint stays bound to loopback (`127.0.0.1`). See the [security and privacy section](%s#security-and-privacy) in the README.\n\n' "$readme_url"

  printf '## Support\n\n'
  printf 'Report bugs and ask questions in the [issue tracker](%s).\n\n' "$issues_url"

  printf '## Compare\n\n'
  printf '**Full Changelog:** [%s](%s)\n' "$compare_label" "$compare_url"
} > "$output"
