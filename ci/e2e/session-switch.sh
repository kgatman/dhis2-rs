#!/usr/bin/env bash
# Runs ci/e2e/session-switch.py against a fresh Java server and a gateway in front of it.
# Same environment variables as ci/e2e/run.sh (DHIS2_CORE_DIR, DHIS2_IMAGE, GATEWAY_IMAGE,
# SKIP_GATEWAY_BUILD). Its own compose project, so it does not touch run.sh's stack.
set -euo pipefail

repo=$(cd "$(dirname "$0")/../.." && pwd)
e2e="${DHIS2_CORE_DIR:-$repo/../dhis2-core}/dhis-2/dhis-test-e2e"
image=${GATEWAY_IMAGE:-dhis2-rust/gateway:local}
project=dhis2rs-session-switch
gw=$project-gateway
logs="$repo/target/e2e"
mkdir -p "$logs"

if [[ -z "${SKIP_GATEWAY_BUILD:-}" ]]; then
  docker build -f "$repo/Dockerfile.gateway" -t "$image" "$repo"
fi
compose=(docker compose -p "$project" --project-directory "$e2e" -f "$e2e/docker-compose.yml")
cleanup() {
  docker logs "$gw" > "$logs/session-switch-gateway.log" 2>&1 || true
  "${compose[@]}" logs --no-color web > "$logs/session-switch-web.log" 2>&1 || true
  docker rm -f "$gw" > /dev/null 2>&1 || true
  "${compose[@]}" down --volumes > /dev/null 2>&1 || true
}
trap cleanup EXIT

"${compose[@]}" up -d web
web=$("${compose[@]}" ps -q web)
network=$(docker inspect -f '{{range $k, $_ := .NetworkSettings.Networks}}{{println $k}}{{end}}' "$web" | head -1)
docker run -d --name "$gw" --network "$network" -p 127.0.0.1::8080 --user 0 \
  -e DHIS2_HOME=/tmp/dhis2 -e GATEWAY_JAVA_UPSTREAM=http://web:8080 -e RUST_LOG=info \
  -v "$e2e/config/dhis2_home/dhis.conf:/tmp/dhis2/dhis.conf:ro" \
  -v "$repo/config/routes.toml:/etc/dhis2-rust/routes.toml:ro" "$image" > /dev/null

java="http://127.0.0.1:$("${compose[@]}" port web 8080 | sed 's/.*://')"
gateway="http://127.0.0.1:$(docker port "$gw" 8080 | head -1 | sed 's/.*://')"
echo "waiting for Java at $java"
for _ in $(seq 200); do
  curl -sf -m 5 -u admin:district -o /dev/null "$java/api/me" && break
  sleep 3
done
curl -sf -m 5 -u admin:district -o /dev/null "$java/api/me" || { echo "Java did not start" >&2; exit 1; }

"$repo/corpus/phase2/setup.sh" "$java" > /dev/null
status=0
python3 "$repo/ci/e2e/session-switch.py" "$java" "$gateway" || status=$?

# Equal answers only count if Rust gave them.
docker stop "$gw" > /dev/null
summary=$(docker logs "$gw" 2>&1 | sed 's/\x1b\[[0-9;]*m//g' | grep -E 'route summary|fallback to Java' || true)
echo "$summary" | grep 'fallback to Java' | grep -o 'path=.*' | sort | uniq -c || true
echo "$summary" | grep 'route summary' || true
for route in 'GET /api/constants' 'GET /api/constants/{uid}'; do
  echo "$summary" | grep 'route summary' | grep -F "route=$route rust=" | grep -qvF 'rust=0 ' \
    || { echo "Rust answered nothing on $route" >&2; status=1; }
done
exit "$status"
