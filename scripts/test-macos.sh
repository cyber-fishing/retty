#!/bin/sh
# Retty.app native AppKit regression entry point. See docs/macos-testing.md.
set -eu
script_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
exec /usr/bin/env python3 -B "$script_dir/test-macos.py" "$@"
