#!/usr/bin/env sh
# Build the Context Mode program for this system; see scripts/build.sh.
exec sh "$(dirname "$0")/../scripts/build.sh" "$(dirname "$0")" context-mode-plugin
