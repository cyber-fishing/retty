#!/usr/bin/env bash
# Build the current self-contained release before launching, as Pica does.
# Never make development startup depend on a previously prepared payload directory.
set -euo pipefail
script=${BASH_SOURCE[0]}
while [[ -L "$script" ]]; do
  dir=$(cd -P "$(dirname "$script")" && pwd)
  script=$(readlink "$script")
  [[ "$script" = /* ]] || script="$dir/$script"
done
cd "$(dirname "$script")"

scripts/bundle.sh
out=${CARGO_TARGET_DIR:-target}
if [[ $(uname -s) == Darwin ]]; then
  exec "$out/release/Retty.app/Contents/MacOS/retty" "$@"
fi
exec "$out/release/retty" "$@"
