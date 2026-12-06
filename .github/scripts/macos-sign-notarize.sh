#!/usr/bin/env bash
# Sign and notarize the macOS release bundle.
#
# Usage: macos-sign-notarize.sh APP_BUNDLE CLI_BINARY
#
# Three modes, chosen by the environment:
#
#   unsigned   No signing secrets are set. The bundle is left exactly as built,
#              a warning is printed, and the step succeeds so a fork, a
#              contributor build, or a release before the certificate exists
#              still publishes. Set MACOS_SIGNING_REQUIRED=1 to fail instead.
#   signed     Certificate and identity are set, notary credentials are not.
#              The bundle is signed with the hardened runtime and a secure
#              timestamp. Set MACOS_NOTARY_REQUIRED=1 to fail instead.
#   notarized  Both sets are present. The bundle is signed, submitted to
#              Apple's notary service, stapled, and checked with Gatekeeper.
#
# Environment for signing:
#   MACOS_SIGNING_IDENTITY     "Developer ID Application: Name (TEAMID)"
#   MACOS_CERTIFICATE_P12      base64 of the exported Developer ID .p12
#   MACOS_CERTIFICATE_PASSWORD password for that .p12
#
# Environment for notarization, one of two routes:
#   App Store Connect API key (preferred):
#     MACOS_NOTARY_KEY_ID, MACOS_NOTARY_ISSUER_ID, MACOS_NOTARY_KEY
#     (MACOS_NOTARY_KEY is base64 of the AuthKey_<key id>.p8 file)
#   Apple ID:
#     MACOS_NOTARY_APPLE_ID, MACOS_NOTARY_TEAM_ID, MACOS_NOTARY_PASSWORD
#     (the password must be an app-specific password)
#
# MACOS_SIGN_DRY_RUN=1 prints the plan without touching a keychain or the
# network, so the credential logic can be exercised on any operating system.
set -euo pipefail

app="${1:?usage: macos-sign-notarize.sh APP_BUNDLE CLI_BINARY}"
cli="${2:?usage: macos-sign-notarize.sh APP_BUNDLE CLI_BINARY}"
dry_run="${MACOS_SIGN_DRY_RUN:-0}"

fail() {
  printf '::error::%s\n' "$*" >&2
  exit 1
}

warn() {
  printf '::warning::%s\n' "$*" >&2
}

say() {
  printf '%s\n' "$*"
}

summary() {
  if [ -n "${GITHUB_STEP_SUMMARY:-}" ]; then
    printf '%s\n' "$*" >> "$GITHUB_STEP_SUMMARY"
  fi
}

signing_identity="${MACOS_SIGNING_IDENTITY:-}"
certificate="${MACOS_CERTIFICATE_P12:-}"
certificate_password="${MACOS_CERTIFICATE_PASSWORD:-}"
notary_key_id="${MACOS_NOTARY_KEY_ID:-}"
notary_issuer_id="${MACOS_NOTARY_ISSUER_ID:-}"
notary_key="${MACOS_NOTARY_KEY:-}"
notary_apple_id="${MACOS_NOTARY_APPLE_ID:-}"
notary_team_id="${MACOS_NOTARY_TEAM_ID:-}"
notary_password="${MACOS_NOTARY_PASSWORD:-}"

want_sign=false
if [ -n "$signing_identity" ] || [ -n "$certificate" ]; then
  want_sign=true
fi

if [ "$want_sign" = true ]; then
  missing=()
  [ -n "$signing_identity" ] || missing+=(MACOS_SIGNING_IDENTITY)
  [ -n "$certificate" ] || missing+=(MACOS_CERTIFICATE_P12)
  [ -n "$certificate_password" ] || missing+=(MACOS_CERTIFICATE_PASSWORD)
  if [ "${#missing[@]}" -gt 0 ]; then
    fail "macOS signing is half configured: ${missing[*]} must also be set."
  fi
fi

key_route=false
if [ -n "$notary_key_id" ] || [ -n "$notary_issuer_id" ] || [ -n "$notary_key" ]; then
  key_route=true
  missing=()
  [ -n "$notary_key_id" ] || missing+=(MACOS_NOTARY_KEY_ID)
  [ -n "$notary_issuer_id" ] || missing+=(MACOS_NOTARY_ISSUER_ID)
  [ -n "$notary_key" ] || missing+=(MACOS_NOTARY_KEY)
  if [ "${#missing[@]}" -gt 0 ]; then
    fail "the App Store Connect notary key is half configured: ${missing[*]} must also be set."
  fi
fi

apple_route=false
if [ -n "$notary_apple_id" ] || [ -n "$notary_team_id" ] || [ -n "$notary_password" ]; then
  apple_route=true
  missing=()
  [ -n "$notary_apple_id" ] || missing+=(MACOS_NOTARY_APPLE_ID)
  [ -n "$notary_team_id" ] || missing+=(MACOS_NOTARY_TEAM_ID)
  [ -n "$notary_password" ] || missing+=(MACOS_NOTARY_PASSWORD)
  if [ "${#missing[@]}" -gt 0 ]; then
    fail "the Apple ID notary credentials are half configured: ${missing[*]} must also be set."
  fi
fi

if [ "$key_route" = true ] && [ "$apple_route" = true ]; then
  fail "set either the App Store Connect notary key or the Apple ID credentials, not both."
fi
want_notarize=false
if [ "$key_route" = true ] || [ "$apple_route" = true ]; then
  want_notarize=true
fi

if [ "$want_sign" = false ]; then
  message="No Developer ID secrets are set, so ${app} is published unsigned."
  if [ "${MACOS_SIGNING_REQUIRED:-0}" = "1" ]; then
    fail "$message MACOS_SIGNING_REQUIRED is set."
  fi
  printf '::notice::%s macOS blocks the first launch until the user right-clicks the app and chooses Open, or clears the download quarantine flag, as the README describes.\n' "$message"
  say "$message"
  summary "- macOS bundle: unsigned (no Developer ID certificate secrets)."
  exit 0
fi

if [ "$want_notarize" = false ]; then
  message="Signing secrets are set but no notary credentials are, so ${app} is signed but not notarized."
  if [ "${MACOS_NOTARY_REQUIRED:-0}" = "1" ]; then
    fail "$message MACOS_NOTARY_REQUIRED is set."
  fi
  warn "$message Gatekeeper checks the signature online at first launch."
fi

if [ "$dry_run" = "1" ]; then
  say "Dry run: would sign ${cli} and ${app} as \"${signing_identity}\""
  say "  codesign --force --options runtime --timestamp --sign \"${signing_identity}\" ${cli}"
  say "  codesign --force --options runtime --timestamp --sign \"${signing_identity}\" ${app}/Contents/MacOS/cutbear"
  say "  codesign --force --options runtime --timestamp --sign \"${signing_identity}\" ${app}"
  if [ "$want_notarize" = true ]; then
    if [ "$key_route" = true ]; then
      say "  xcrun notarytool submit <zip> --key <AuthKey.p8> --key-id ${notary_key_id} --issuer ${notary_issuer_id} --wait"
    else
      say "  xcrun notarytool submit <zip> --apple-id ${notary_apple_id} --team-id ${notary_team_id} --wait"
    fi
    say "  xcrun stapler staple ${app}"
    say "  xcrun stapler validate ${app}"
    say "  spctl --assess --type execute ${app}"
  fi
  if [ "$want_notarize" = true ]; then
    summary "- macOS bundle: signed and notarized (dry run)."
  else
    summary "- macOS bundle: signed (dry run)."
  fi
  exit 0
fi

[ "$(uname -s)" = "Darwin" ] || fail "signing and notarization need macOS, but this is $(uname -s)."
for path in "$app" "$cli"; do
  [ -e "$path" ] || fail "missing ${path}; assemble the bundle before signing it."
done

work="$(mktemp -d)"
keychain="${work}/build.keychain-db"
keychain_password="$(head -c 24 /dev/urandom | base64 | tr -d '\n')"
cleanup() {
  security delete-keychain "$keychain" >/dev/null 2>&1 || true
  rm -rf "$work"
}
trap cleanup EXIT

certificate_path="${work}/certificate.p12"
printf '%s' "$certificate" | openssl base64 -d -A -out "$certificate_path"

security create-keychain -p "$keychain_password" "$keychain"
security set-keychain-settings -lut 21600 "$keychain"
security unlock-keychain -p "$keychain_password" "$keychain"
security import "$certificate_path" -k "$keychain" -P "$certificate_password" \
  -T /usr/bin/codesign >/dev/null
security set-key-partition-list -S apple-tool:,apple:,codesign: -s \
  -k "$keychain_password" "$keychain" >/dev/null
existing_keychains="$(security list-keychains -d user | tr -d '"' | xargs)"
# shellcheck disable=SC2086 # the existing keychains are a word list of paths
security list-keychains -d user -s "$keychain" $existing_keychains

sign() {
  codesign --force --options runtime --timestamp --sign "$signing_identity" "$1"
}

sign "$cli"
main_executable="${app}/Contents/MacOS/cutbear"
[ -e "$main_executable" ] || fail "the bundle has no ${main_executable}."
sign "$main_executable"
sign "$app"

codesign --verify --strict --verbose=2 "$cli"
codesign --verify --deep --strict --verbose=2 "$app"
authority="$(codesign -dv --verbose=4 "$app" 2>&1 | sed -n 's/^Authority=//p' | head -n 1)"
case "$authority" in
  "Developer ID Application"*) ;;
  *) fail "the bundle is not signed by a Developer ID certificate (authority: ${authority:-none})." ;;
esac
say "Signed ${app} as ${authority}."

if [ "$want_notarize" = false ]; then
  summary "- macOS bundle: signed as ${authority}, not notarized."
  exit 0
fi

notary_args=()
if [ "$key_route" = true ]; then
  key_path="${work}/AuthKey.p8"
  printf '%s' "$notary_key" | openssl base64 -d -A -out "$key_path"
  notary_args+=(--key "$key_path" --key-id "$notary_key_id" --issuer "$notary_issuer_id")
else
  notary_args+=(--apple-id "$notary_apple_id" --password "$notary_password" --team-id "$notary_team_id")
fi

archive="${work}/CutBear.zip"
ditto -c -k --keepParent "$app" "$archive"

submission="${work}/submission.json"
submit_status=0
xcrun notarytool submit "$archive" "${notary_args[@]}" --wait \
  --output-format json > "$submission" || submit_status=$?
notarized_status="$(sed -n 's/.*"status"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' "$submission" | tail -n 1)"
submission_id="$(sed -n 's/.*"id"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' "$submission" | tail -n 1)"
if [ "$submit_status" -ne 0 ] || [ "$notarized_status" != "Accepted" ]; then
  if [ -n "$submission_id" ]; then
    xcrun notarytool log "$submission_id" "${notary_args[@]}" >&2 || true
  fi
  fail "the notary service did not accept ${app} (status: ${notarized_status:-unknown}, submission: ${submission_id:-unknown})."
fi
say "Notarized ${app} (submission ${submission_id})."

xcrun stapler staple "$app"
xcrun stapler validate "$app"
spctl --assess --type execute --verbose=4 "$app" \
  || fail "Gatekeeper rejected ${app} after stapling."
say "Stapled the notarization ticket and Gatekeeper accepted ${app}."
summary "- macOS bundle: signed as ${authority}, notarized, stapled, and accepted by Gatekeeper."
