#!/usr/bin/env bash
# Signs a release (docs/release-flow.md, "Signed checksums"): writes SHA256SUMS for the files given, then
# SHA256SUMS.sig beside them, one base64 Ed25519 signature per line over "horizon release <tag>\n" + SHA256SUMS,
# for every key set in RELEASE_SIGNING_KEY and RELEASE_SIGNING_KEY_NEXT (base64 PKCS#8, the `release`
# environment's secrets). With RELEASE_SIGNING_KEY_MLDSA65 set it also writes SHA256SUMS.mldsa65.sig, the same
# message signed with ML-DSA-65 (FIPS 204; needs OpenSSL 3.5+), the post-quantum half of a hybrid signature;
# without it the release is signed with Ed25519 alone, as before, and the log says so.
# The job that runs this holds the private keys, so it runs nothing from the repository but this file, which
# calls only the runner's sha256sum and OpenSSL; the publish job then checks the result with
# horizon-release-sign, as `horizon-server update` does.
# EPHEMERAL=yes (dry runs) signs with throwaway keys instead and writes their public keys to ephemeral.pub and
# (when OpenSSL has ML-DSA) ephemeral-mldsa65.pub.
#   tools/ci/sign_release.sh v2026.10.19 dist/horizon-linux-x86_64.tar.gz dist/horizon-windows-x64.zip ...
set -euo pipefail
tag=$1; shift
dir=$(dirname "$1")
openssl=${OPENSSL:-openssl}
if command -v sha256sum > /dev/null; then sha=(sha256sum); else sha=(shasum -a 256); fi
umask 077
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

names=()
for file in "$@"; do
  [[ "$(dirname "$file")" == "$dir" ]] || { echo "$file: every file must be in $dir" >&2; exit 1; }
  names+=("$(basename "$file")")
done
(cd "$dir" && "${sha[@]}" -- "${names[@]}") > "$dir/SHA256SUMS"
{ printf 'horizon release %s\n' "$tag"; cat "$dir/SHA256SUMS"; } > "$work/message"
rm -f "$dir/SHA256SUMS.sig" "$dir/SHA256SUMS.mldsa65.sig" "$dir/ephemeral.pub" "$dir/ephemeral-mldsa65.pub"

sign_with() {  # the key file in $1, the signature file to add a line to in $2
  "$openssl" pkeyutl -sign -rawin -inkey "$1" -keyform DER -in "$work/message" -out "$work/signature"
  # base64 of the signature on one line (GNU base64 wraps at 76 characters).
  base64 < "$work/signature" | tr -d '\n' >> "$2"
  echo >> "$2"
  rm -f "$1" "$work/signature"
}

# The raw public key of the private key file $1: the end of its SubjectPublicKeyInfo, $2 bytes long.
public_of() {
  "$openssl" pkey -inform DER -in "$1" -pubout -outform DER | tail -c "$2" | base64 | tr -d '\n'
}

has_ml_dsa() { "$openssl" list -signature-algorithms 2> /dev/null | grep -q 'ML-DSA-65'; }

pq=$dir/SHA256SUMS.mldsa65.sig
if [[ -n "${EPHEMERAL:-}" ]]; then
  "$openssl" genpkey -algorithm ed25519 -outform DER -out "$work/key"
  public_of "$work/key" 32 > "$dir/ephemeral.pub"
  sign_with "$work/key" "$dir/SHA256SUMS.sig"
  if has_ml_dsa; then
    "$openssl" genpkey -algorithm ML-DSA-65 -outform DER -out "$work/key"
    public_of "$work/key" 1952 > "$dir/ephemeral-mldsa65.pub"
    sign_with "$work/key" "$pq"
  else
    echo "$("$openssl" version) has no ML-DSA-65: dry run signed with Ed25519 alone"
  fi
else
  for name in RELEASE_SIGNING_KEY RELEASE_SIGNING_KEY_NEXT; do
    if [[ -n "${!name:-}" ]]; then
      # From the environment into a private temporary file: never an argument, never printed.
      printf '%s' "${!name}" | base64 --decode > "$work/key"
      sign_with "$work/key" "$dir/SHA256SUMS.sig"
    fi
  done
  if [[ -z "${RELEASE_SIGNING_KEY_MLDSA65:-}" ]]; then
    echo "RELEASE_SIGNING_KEY_MLDSA65 is not set: no post-quantum signature (SHA256SUMS.mldsa65.sig), Ed25519 only"
  elif ! has_ml_dsa; then
    echo "RELEASE_SIGNING_KEY_MLDSA65 is set but $("$openssl" version) has no ML-DSA-65 (needs OpenSSL 3.5+)" >&2
    exit 1
  else
    printf '%s' "$RELEASE_SIGNING_KEY_MLDSA65" | base64 --decode > "$work/key"
    sign_with "$work/key" "$pq"
  fi
fi
count() { [[ -f "$1" ]] && echo "$(wc -l < "$1" | tr -d ' ') $2 key(s)" || echo "no $2 key"; }
echo "$tag: SHA256SUMS lists ${#names[@]} files; signed with $(count "$dir/SHA256SUMS.sig" Ed25519), $(count "$pq" ML-DSA-65)"
