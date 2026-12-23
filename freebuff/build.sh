#!/usr/bin/env sh
# Build the Freebuff driver; see scripts/build.sh. Windows only: that is
# the one system the driver is verified on.
case "$(uname -s)" in
  MINGW* | MSYS* | CYGWIN*) ;;
  *) echo "freebuff: the driver is built and verified on Windows only" >&2; exit 1 ;;
esac
exec sh "$(dirname "$0")/../scripts/build.sh" "$(dirname "$0")" freebuff-driver
