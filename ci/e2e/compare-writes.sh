#!/usr/bin/env bash
# Runs ci/e2e/compare-writes.py against a fresh Java server and a gateway in front of it, both
# configured so that Rust may write: Java's cache invalidation is on, and its query region without a
# name expires at once (docs/adr/0010-cache-coherence-of-writes.md). Audits go to the log and the
# database.
#
# Same environment variables as compare-java.sh, and E2E_SUBNET (e.g. 10.231.79): the first three
# numbers of the stack's network, where the default one is taken. Its own compose project, E2E_PROJECT.
# PART="writes 1/5" compares a fifth of the writes only, PART=other all but the writes.
# KEEP_STACK=1 leaves everything running, and prints how to compare again and how to clean up.
set -euo pipefail

repo=$(cd "$(dirname "$0")/../.." && pwd)
core="${DHIS2_CORE_DIR:-$repo/../dhis2-core}/dhis-2"
e2e="$core/dhis-test-e2e"
image=${GATEWAY_IMAGE:-dhis2-rust/gateway:local}
project=${E2E_PROJECT:-dhis2rs-writes}
gw=$project-gateway
logs="$repo/target/e2e"
mkdir -p "$logs"
config=$(mktemp -d)

if [[ -z "${SKIP_GATEWAY_BUILD:-}" ]]; then
  docker build -f "$repo/Dockerfile.gateway" -t "$image" "$repo"
fi

{
  grep -v '^audit\.' "$e2e/config/dhis2_home/dhis.conf"
  printf '\n%s\n' 'redis.cache.invalidation.enabled = on' 'redis.password = writes' \
    'cache.ehcache.config.file = file:///opt/dhis2/ehcache.xml' 'audit.database = on' 'audit.logger = on'
} > "$config/dhis.conf"
python3 - "$core/dhis-support/dhis-support-hibernate/src/main/resources/ehcache.xml" > "$config/ehcache.xml" <<'PY'
import re, sys
text = open(sys.argv[1]).read()
text, n = re.subn(r'(<cache\s+alias="default-query-results-region"[^>]*?)\s*(?:/>|>(?:\s*<!--.*?-->)?\s*</cache>)',
                  r'\1><expiry><ttl unit="millis">1</ttl></expiry></cache>', text)
if n != 1:
    sys.exit("ehcache.xml: default-query-results-region not found as expected")
print(text, end="")
PY
chmod -R a+rX "$config"
# Java (not root) and the gateway write their audits to the same file (docs/adr/0012-metadata-audits.md)
mkdir "$config/logs"
chmod 777 "$config/logs"
{
  cat <<YAML
services:
  web:
    volumes:
      - $config/dhis.conf:/opt/dhis2/dhis.conf:ro
      - $config/ehcache.xml:/opt/dhis2/ehcache.xml:ro
      - $config/logs:/opt/dhis2/logs
  redis:
    command: ["redis-server", "--requirepass", "writes"]
YAML
  if [[ -n "${E2E_SUBNET:-}" ]]; then
    printf 'networks:\n  default:\n    ipam: !override\n      config:\n        - subnet: %s.0/24\n' "$E2E_SUBNET"
  fi
} > "$config/compose.yml"

compose=(docker compose -p "$project" --project-directory "$e2e" -f "$e2e/docker-compose.yml"
  -f "$repo/ci/e2e/docker-compose.compare.yml" -f "$config/compose.yml")
cleanup() {
  docker logs "$gw" > "$logs/writes-gateway.log" 2>&1 || true
  "${compose[@]}" logs --no-color web > "$logs/writes-web.log" 2>&1 || true
  docker rm -f "$gw" > /dev/null 2>&1 || true
  "${compose[@]}" down --volumes > /dev/null 2>&1 || true
  rm -rf "$config"
}
[[ -n "${KEEP_STACK:-}" ]] || trap cleanup EXIT

"${compose[@]}" up -d web
web=$("${compose[@]}" ps -q web)
network=$(docker inspect -f '{{range $k, $_ := .NetworkSettings.Networks}}{{println $k}}{{end}}' "$web" | head -1)
# As in compare-java.sh: dhis.conf allows this address and that of the host to impersonate, which
# /api/me shows. In another subnet neither is allowed.
address=()
[[ -n "${E2E_SUBNET:-}" ]] || address=(--ip 172.30.0.10)
docker run -d --name "$gw" --network "$network" "${address[@]}" -p 127.0.0.1::8080 --user 0 \
  -e DHIS2_HOME=/opt/dhis2 -e GATEWAY_JAVA_UPSTREAM=http://web:8080 -e RUST_LOG=info,dhis_web=debug \
  -v "$config/dhis.conf:/opt/dhis2/dhis.conf:ro" -v "$config/logs:/opt/dhis2/logs" \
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
db=$("${compose[@]}" ps -q db)
if [[ -n "${KEEP_STACK:-}" ]]; then
  echo "again: python3 ci/e2e/compare-writes.py $java $gateway $db $gw $config/logs/dhis-audit.log"
  echo "clean up: docker rm -f $gw; docker compose -p $project down --volumes; rm -rf $config"
fi
python3 "$repo/ci/e2e/compare-writes.py" "$java" "$gateway" "$db" "$gw" "$config/logs/dhis-audit.log" | tee "$logs/compare-writes.log"
if [[ "${PART:-}" != writes* ]]; then
  python3 "$repo/ci/e2e/compare-csv.py" "$java" "$gateway" "$gw" | tee "$logs/compare-csv.log"
  python3 "$repo/ci/e2e/compare-datastore.py" "$java" "$gateway" "$db" "$gw" | tee "$logs/compare-datastore.log"
  python3 "$repo/ci/e2e/compare-datavalues.py" "$java" "$gateway" "$db" "$gw" "$config/logs/dhis-audit.log" | tee "$logs/compare-datavalues.log"
  python3 "$repo/ci/e2e/compare-settings.py" "$java" "$gateway" "$db" "$gw" | tee "$logs/compare-settings.log"
  python3 "$repo/ci/e2e/compare-http.py" "$java" "$gateway" | tee "$logs/compare-http.log"
  python3 "$repo/ci/e2e/compare-tracker.py" "$java" "$gateway" "$gw" | tee "$logs/compare-tracker.log"
  python3 "$repo/ci/e2e/compare-analytics.py" "$java" "$gateway" "$db" "$gw" | tee "$logs/compare-analytics.log"
  if [[ -z "${KEEP_STACK:-}" ]]; then
    docker stop "$gw" > /dev/null  # it then logs who answered what
    summary=$(docker logs "$gw" 2>&1 | sed 's/\x1b\[[0-9;]*m//g' | sed -n 's/.*route summary route=//p')
    status=0
    while read -r route; do
      grep -F "GET $route rust=" <<< "$summary" | grep -qvF ' rust=0 ' \
        || { echo "Rust answered nothing on $route" >&2; status=1; }
    done < "$repo/ci/e2e/routes-of-other.txt"
    exit "$status"
  fi
fi
