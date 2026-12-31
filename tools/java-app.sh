#!/usr/bin/env bash
# Copies DHIS2's classes and libraries out of a server image into <dir>/classes and <dir>/libs,
# for the generators in tools/. The image holds an executable WAR (/app/dhis.war).
#
# Usage: tools/java-app.sh [dir]     (default target/java/app; image: DHIS2_IMAGE)
set -euo pipefail
repo=$(cd "$(dirname "$0")/.." && pwd)
image=${DHIS2_IMAGE:-dhis2/core-dev:local}
app=${1:-$repo/target/java/app}
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
cid=$(docker create "$image")
docker cp -q "$cid:/app/dhis.war" "$work/dhis.war"
docker rm -f "$cid" > /dev/null
(cd "$work" && unzip -q dhis.war 'WEB-INF/*')
mkdir -p "$app/libs"
rm -rf "$app/classes" "$app"/libs/*.jar
mv "$work/WEB-INF/classes" "$app/classes"
mv "$work"/WEB-INF/lib/*.jar "$work"/WEB-INF/lib-provided/*.jar "$app/libs/"
mv "$work/dhis.war" "$app/dhis.war"
