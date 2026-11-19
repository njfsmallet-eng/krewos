#!/usr/bin/env bash
# Hermetic self-test for scripts/check-secrets.sh (runs against a temporary tree, not the repo).
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
fake_root="$(mktemp -d)"
trap 'rm -rf "$fake_root"' EXIT
mkdir -p "$fake_root/scripts"
cp "$ROOT/scripts/check-secrets.sh" "$fake_root/scripts/"

assert_fails_with() {
  local expected="$1"
  local out
  if out="$(bash "$fake_root/scripts/check-secrets.sh" "$fake_root" 2>&1)"; then
    echo "expected failure containing '$expected', but check passed" >&2
    exit 1
  fi
  if [[ "$out" != *"$expected"* ]]; then
    echo "expected '$expected' in output, got: $out" >&2
    exit 1
  fi
}

# 1. Clean tree passes.
echo "clean content" >"$fake_root/notes.txt"
printf 'KREWOS_LLM_API_KEY=\nKREWOS_AUTH_PASSWORD_HASH=your_hash_here\n' >"$fake_root/.env.example"
bash "$fake_root/scripts/check-secrets.sh" "$fake_root" >/dev/null || {
  echo "expected clean tree to pass" >&2
  exit 1
}

# 2. Private key blocks fail.
dashes="-----"
for kind in "" "RSA " "EC " "OPENSSH "; do
  printf '%sBEGIN %sPRIVATE KEY%s\n' "$dashes" "$kind" "$dashes" >"$fake_root/notes.txt"
  assert_fails_with "Possible private key block in notes.txt"
done
echo "clean content" >"$fake_root/notes.txt"

# 3. Provider / cloud tokens fail (constructed at runtime so this test file stays clean).
printf 'AKIA%s\n' "0123456789ABCDEF" >"$fake_root/notes.txt"
assert_fails_with "Possible AWS access key in notes.txt"

printf 'ghp_%s\n' "0123456789abcdefghij0123" >"$fake_root/notes.txt"
assert_fails_with "Possible GitHub token in notes.txt"

printf 'sk-%s\n' "0123456789abcdefghij0123" >"$fake_root/notes.txt"
assert_fails_with "Possible OpenAI API key in notes.txt"

printf 'sk-ant-%s\n' "api03-0123456789abcdefghij" >"$fake_root/notes.txt"
assert_fails_with "Possible Anthropic API key in notes.txt"

printf 'AIza%s\n' "0123456789abcdefghijklmnopqrstuvwxy" >"$fake_root/notes.txt"
assert_fails_with "Possible Google/Gemini API key in notes.txt"
echo "clean content" >"$fake_root/notes.txt"

# 4. Forbidden .env files fail.
echo "SECRET=1" >"$fake_root/.env"
assert_fails_with "Forbidden env file tracked in git: .env"
rm -f "$fake_root/.env"

# 5. Non-placeholder long secret in .env.example fails.
printf 'KREWOS_LLM_API_KEY=%s\n' "liveSecretValue1234567890" >"$fake_root/.env.example"
assert_fails_with ".env.example should use empty or placeholder values only"
