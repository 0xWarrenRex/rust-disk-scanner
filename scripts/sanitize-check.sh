#!/usr/bin/env bash
# Automated Privacy & Binary Sanitization Check (macOS / Linux)
set -euo pipefail

cd "$(dirname "$0")/.."

BINARY_PATH="${1:-dist/RustDisk}"
CURRENT_USER="${USER:-}"
FAILED=0

echo "=== Privacy & Build Sanitization Check ==="

echo "[1/2] Checking Git-tracked files..."
while IFS= read -r file; do
  case "$file" in
    PRIVACY_SANITIZATION.md|scripts/sanitize-check.*) continue ;;
  esac
  [ -f "$file" ] || continue

  if grep -En '(C:\\Users\\[^\\[:space:]]+|/Users/[^/[:space:]]+|/home/[^/[:space:]]+)' "$file" >/dev/null 2>&1; then
    echo "  [FAIL] Local path pattern found in $file"
    FAILED=1
  fi

  if [ -n "$CURRENT_USER" ] && [ "${#CURRENT_USER}" -ge 3 ]; then
    if grep -Fi "$CURRENT_USER" "$file" >/dev/null 2>&1; then
      echo "  [FAIL] Current OS username found in $file"
      FAILED=1
    fi
  fi
done < <(git ls-files)

echo "[2/2] Checking compiled binary ($BINARY_PATH)..."
if [ -f "$BINARY_PATH" ]; then
  for term in 'C:\Users\' '/Users/' '/home/'; do
    if strings "$BINARY_PATH" | grep -Fi "$term" >/dev/null 2>&1; then
      echo "  [FAIL] Binary contains path prefix: $term"
      FAILED=1
    fi
  done
  case "$(echo "$CURRENT_USER" | tr '[:upper:]' '[:lower:]')" in
    runner|root|admin|administrator|user|builder|"") ;;
    *)
      if [ "${#CURRENT_USER}" -ge 3 ]; then
        if strings "$BINARY_PATH" | grep -Fi "$CURRENT_USER" >/dev/null 2>&1; then
          echo "  [FAIL] Binary contains current OS username"
          FAILED=1
        fi
      fi
      ;;
  esac
else
  echo "  [SKIP] Binary not found at $BINARY_PATH"
fi

if [ "$FAILED" -ne 0 ]; then
  echo "[ERROR] Sanitization check FAILED."
  exit 1
fi

echo "[PASS] All privacy and binary sanitization checks passed (0 leaks)."
