#!/usr/bin/env bash
# Fails if tracked files contain secret tokens, private keys, or forbidden local .env files.
# Usage: bash scripts/check-secrets.sh [DIR]
set -euo pipefail

ROOT="$(cd "${1:-$(dirname "${BASH_SOURCE[0]}")/..}" && pwd)"
errors=()

COMBINED_REGEX='(AKIA[0-9A-Z]{16}|ghp_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,}|sk-ant-[A-Za-z0-9_-]{20,}|sk-[A-Za-z0-9]{20,}|AIza[0-9A-Za-z_-]{35}|-----BEGIN (RSA |EC |OPENSSH )?PRIVATE KEY-----|xox[baprs]-[A-Za-z0-9-]{10,})'

is_forbidden_env() {
  local base="$1"
  [[ "$base" == ".env.example" ]] && return 1
  [[ "$base" == .env* ]] && return 0
  return 1
}

list_tracked_files() {
  if git -C "$ROOT" rev-parse --is-inside-work-tree >/dev/null 2>&1; then
    git -C "$ROOT" ls-files -z
  else
    find "$ROOT" -type f -print0 | while IFS= read -r -d '' f; do
      rel="${f#"$ROOT"/}"
      case "$rel" in
        .git/* | node_modules/* | target/* | dist/* | dist-site/* | dist-org/* | build/* | .turbo/* | data/*) continue ;;
      esac
      printf '%s\0' "$rel"
    done
  fi
}

while IFS= read -r -d '' rel; do
  [[ -z "$rel" ]] && continue
  file="$ROOT/$rel"

  base="$(basename "$rel")"
  if is_forbidden_env "$base"; then
    errors+=("Forbidden env file tracked in git: $rel")
    continue
  fi

  [[ -f "$file" ]] || continue
  [[ "$rel" == scripts/check-secrets.sh ]] && continue

  size=$(wc -c <"$file" 2>/dev/null || echo 0)
  ((size == 0 || size > 524288)) && continue

  if grep -IqE -- "$COMBINED_REGEX" "$file" 2>/dev/null; then
    if grep -IqE 'AKIA[0-9A-Z]{16}' "$file" 2>/dev/null; then
      errors+=("Possible AWS access key in $rel")
    fi
    if grep -IqE 'ghp_[A-Za-z0-9]{20,}' "$file" 2>/dev/null; then
      errors+=("Possible GitHub token in $rel")
    fi
    if grep -IqE 'github_pat_[A-Za-z0-9_]{20,}' "$file" 2>/dev/null; then
      errors+=("Possible GitHub fine-grained token in $rel")
    fi
    if grep -IqE 'sk-ant-[A-Za-z0-9_-]{20,}' "$file" 2>/dev/null; then
      errors+=("Possible Anthropic API key in $rel")
    fi
    if grep -IqE 'sk-[A-Za-z0-9]{20,}' "$file" 2>/dev/null; then
      errors+=("Possible OpenAI API key in $rel")
    fi
    if grep -IqE 'AIza[0-9A-Za-z_-]{35}' "$file" 2>/dev/null; then
      errors+=("Possible Google/Gemini API key in $rel")
    fi
    if grep -IqE -- '-----BEGIN (RSA |EC |OPENSSH )?PRIVATE KEY-----' "$file" 2>/dev/null; then
      errors+=("Possible private key block in $rel")
    fi
    if grep -IqE 'xox[baprs]-[A-Za-z0-9-]{10,}' "$file" 2>/dev/null; then
      errors+=("Possible Slack token in $rel")
    fi
  fi

  if [[ "$base" == ".env.example" ]]; then
    while IFS= read -r line; do
      line="${line%%#*}"
      line="$(echo "$line" | xargs)"
      [[ -z "$line" ]] && continue
      value="${line#*=}"
      value="$(echo "$value" | xargs)"
      [[ -z "$value" ]] && continue
      if [[ "$value" =~ [a-zA-Z0-9]{16,} ]] && [[ ! "$value" =~ ^(your|changeme|placeholder) ]]; then
        errors+=("$rel: .env.example should use empty or placeholder values only")
      fi
    done <"$file"
  fi
done < <(list_tracked_files)

if ((${#errors[@]} > 0)); then
  echo "Secret check failed:"
  for e in "${errors[@]}"; do
    echo "  - $e"
  done
  exit 1
fi

echo "Secret check passed."
