#!/usr/bin/env sh
# Build the Worktrunk program for this system; see scripts/build.sh.
# Worktrunk itself is not needed: the plugin finds or installs it at run time.
exec sh "$(dirname "$0")/../scripts/build.sh" "$(dirname "$0")" worktrunk-plugin
