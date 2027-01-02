#!/usr/bin/env bash
# Compares a gateway with the fresh Java server behind it:
#   1. replays the phase-2 corpus (corpus/phase2/*.jsonl) with diffcheck;
#   2. runs ci/e2e/session-switch.py (basic auth together with session cookies).
# Equal answers only count if Rust gave them, so it also fails when Rust answered no request of
# some route in config/routes.toml. That is the evidence for `rust` in the endpoint ledger.
#
# Same environment variables as ci/e2e/run.sh (DHIS2_CORE_DIR, DHIS2_IMAGE, GATEWAY_IMAGE,
# SKIP_GATEWAY_BUILD), and DIFFCHECK (a diffcheck binary; default: built with cargo). Its own
# compose project, so it does not touch run.sh's stack.
set -euo pipefail

repo=$(cd "$(dirname "$0")/../.." && pwd)
e2e="${DHIS2_CORE_DIR:-$repo/../dhis2-core}/dhis-2/dhis-test-e2e"
image=${GATEWAY_IMAGE:-dhis2-rust/gateway:local}
project=dhis2rs-compare
gw=$project-gateway
logs="$repo/target/e2e"
mkdir -p "$logs"

if [[ -z "${SKIP_GATEWAY_BUILD:-}" ]]; then
  docker build -f "$repo/Dockerfile.gateway" -t "$image" "$repo"
fi
if [[ -z "${DIFFCHECK:-}" ]]; then
  (cd "$repo" && cargo build --quiet --locked -p diffcheck)
  DIFFCHECK="$repo/target/debug/diffcheck"
fi
compose=(docker compose -p "$project" --project-directory "$e2e" -f "$e2e/docker-compose.yml"
  -f "$repo/ci/e2e/docker-compose.compare.yml")
cleanup() {
  docker logs "$gw" > "$logs/compare-gateway.log" 2>&1 || true
  "${compose[@]}" logs --no-color web > "$logs/compare-web.log" 2>&1 || true
  docker rm -f "$gw" > /dev/null 2>&1 || true
  "${compose[@]}" down --volumes > /dev/null 2>&1 || true
}
trap cleanup EXIT

# `compose up` and `restart` pick a new host port.
java_ready() {
  java="http://127.0.0.1:$("${compose[@]}" port web 8080 | sed 's/.*://')"
  echo "waiting for Java at $java"
  for _ in $(seq 200); do
    curl -sf -m 5 -u admin:district -o /dev/null "$java/api/me" && return
    sleep 3
  done
  echo "Java did not start" >&2; exit 1
}
# The type Java gives CategoryOption.aggregationType. `BOOLEAN` in some starts, `CONSTANT` in the
# others: two getters share the name and the JVM's method order decides (see PORT_STATUS.md).
aggregation_type() {
  curl -sf -m 60 -u admin:district "$java/api/schemas/categoryOption" | python3 -c '
import json, sys
print(next(p["propertyType"] for p in json.load(sys.stdin)["properties"] if p["name"] == "aggregationType"))'
}

"${compose[@]}" up -d web
java_ready
# Rust writes `CONSTANT`. The type stays for the life of the JVM, so take another one; any other
# difference still fails below, and so does this one if five starts in a row have it.
for start in 1 2 3 4 5; do
  type=$(aggregation_type)
  [[ $type == BOOLEAN && $start != 5 ]] || break
  echo "Java describes CategoryOption.aggregationType as BOOLEAN; restarting it"
  "${compose[@]}" restart web
  java_ready
done
web=$("${compose[@]}" ps -q web)
network=$(docker inspect -f '{{range $k, $_ := .NetworkSettings.Networks}}{{println $k}}{{end}}' "$web" | head -1)
# The address dhis.conf allows to impersonate, and Java's DHIS2_HOME: both show in responses.
docker run -d --name "$gw" --network "$network" --ip 172.30.0.10 -p 127.0.0.1::8080 --user 0 \
  -e DHIS2_HOME=/opt/dhis2 -e GATEWAY_JAVA_UPSTREAM=http://web:8080 -e RUST_LOG=info \
  -v "$e2e/config/dhis2_home/dhis.conf:/opt/dhis2/dhis.conf:ro" \
  -v "$repo/config/routes.toml:/etc/dhis2-rust/routes.toml:ro" "$image" > /dev/null

gateway="http://127.0.0.1:$(docker port "$gw" 8080 | head -1 | sed 's/.*://')"

"$repo/corpus/phase2/setup.sh" "$java" > /dev/null
status=0
# The corpus only reads, so its files can run at the same time.
declare -A replays=()
for corpus in "$repo"/corpus/phase2/*.jsonl; do
  name=$(basename "$corpus" .jsonl)
  "$DIFFCHECK" --java "$java" --rust "$gateway" --host localhost \
    --rules "$repo/corpus/phase2/rules.toml" "$corpus" > "$logs/compare-$name.log" 2>&1 &
  replays[$name]=$!
done
for name in "${!replays[@]}"; do
  if wait "${replays[$name]}"; then result=equal; else result=DIFFERENT; status=1; fi
  echo "corpus $name: $result; $(grep ' total$' "$logs/compare-$name.log" | tail -1)"
  [[ $result == equal ]] || grep -A14 '^FAIL' "$logs/compare-$name.log" | head -60 || true
done
python3 "$repo/ci/e2e/session-switch.py" "$java" "$gateway" || status=1

docker stop "$gw" > /dev/null
summary=$(docker logs "$gw" 2>&1 | sed 's/\x1b\[[0-9;]*m//g' | sed -n 's/.*route summary route=//p')
echo "$summary"
# A query that fails is answered by Java, so the answers are equal: a wrong column would not show.
if docker logs "$gw" 2>&1 | sed 's/\x1b\[[0-9;]*m//g' | grep -E 'WARN|ERROR' | grep 'query failed' | sort -u -k5 | head -20 | grep .; then
  echo "Rust queries failed" >&2; status=1
fi
while read -r route; do
  # PART=other of compare-writes.sh asks for these, and checks that Rust answers
  grep -qxF "$route" "$repo/ci/e2e/routes-of-other.txt" && continue
  grep -F "GET $route rust=" <<< "$summary" | grep -qvF ' rust=0 ' \
    || { echo "Rust answered nothing on $route" >&2; status=1; }
# (routes for writing have ci/e2e/compare-writes.sh)
done < <(sed -n '/^methods = .*"GET"/{n;s/^path = "\(.*\)"$/\1/p}' "$repo/config/routes.toml")
exit "$status"
