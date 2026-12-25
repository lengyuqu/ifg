#!/usr/bin/env bash
# Run the real-service E2E suite against an isolated local IronForge image.
set -euo pipefail
cd "$(dirname "$0")/.."
case "${1:-}" in
    ""|--fork-mirror|--workflows|--ci-triage|--dashboard-output|--issue-collab|--repo-files|--extension-skill|--release-assets|--repo-policy|--repo-ops|--ci-events|--issue-search|--pr-workflow|--projects|--release-trust|--auth-refresh|--collab-registry) ;;
    *) echo 'usage: scripts/e2e-docker.sh [--fork-mirror|--workflows|--ci-triage|--dashboard-output|--issue-collab|--repo-files|--extension-skill|--release-assets|--repo-policy|--repo-ops|--ci-events|--issue-search|--pr-workflow|--projects|--release-trust|--auth-refresh|--collab-registry]' >&2; exit 2 ;;
esac

baseline=$(sed -n 's/^ironforge_image_id = "\([^"]*\)"/\1/p' Cargo.toml)
image=${IFG_E2E_IMAGE:-$baseline}
if [[ -z "$image" ]] || ! docker image inspect "$image" >/dev/null 2>&1; then
    echo "Local IronForge image not found: $image" >&2
    echo 'Set IFG_E2E_IMAGE to an available local image, or restore the baseline image.' >&2
    exit 1
fi

tmp=$(mktemp -d)
container=''
second=''
cleanup() {
    if [[ -n "$second" ]]; then docker rm -f "$second" >/dev/null 2>&1 || true; fi
    if [[ -n "$container" ]]; then docker rm -f "$container" >/dev/null 2>&1 || true; fi
    rm -rf "$tmp"
}
trap cleanup EXIT
umask 077
printf 'IRONFORGE_JWT_SECRET=%s\n' "$(openssl rand -hex 32)" > "$tmp/env"
if [[ "${1:-}" == --repo-ops ]]; then
    # Mirrors in this scenario only talk to this disposable container.
    printf 'IRONFORGE_ALLOW_LOCAL_OUTBOUND=1\n' >> "$tmp/env"
fi
# The workflow fixtures use shell steps. Run them only in their own
# disposable container, without host mounts or a Docker socket.
scenario=${1:-}
set -- "$image"
if [[ "$scenario" == --workflows || "$scenario" == --ci-triage || "$scenario" == --ci-events ]]; then
    set -- "$image" ironforge serve --repo-root /data/repos --db-url 'sqlite:///data/ironforge.db?mode=rwc' \
        --http-addr 0.0.0.0:8080 --ssh-addr 0.0.0.0:2222 --allow-host-execution
fi
unset IFG_E2E_SSH_PORT
if [[ "$scenario" == --repo-policy ]]; then
    set -- -p 127.0.0.1::2222 "$@"
fi
container=$(docker run -d -p 127.0.0.1::8080 --env-file "$tmp/env" \
    --tmpfs /data:rw,exec,mode=1777 "$@")
port=$(docker port "$container" 8080/tcp | sed -n 's/^127\.0\.0\.1://p')
if [[ ! "$port" =~ ^[0-9]+$ ]]; then
    echo 'Failed to resolve the container HTTP port' >&2
    exit 1
fi
if [[ "$scenario" == --repo-policy ]]; then
    ssh_port=$(docker port "$container" 2222/tcp | sed -n 's/^127\.0\.0\.1://p')
    if [[ ! "$ssh_port" =~ ^[0-9]+$ ]]; then
        echo 'Failed to resolve the container SSH port' >&2
        exit 1
    fi
    export IFG_E2E_SSH_PORT="$ssh_port"
fi
url="http://127.0.0.1:$port"
echo "IronForge image: $(docker image inspect "$image" --format '{{.Id}}')"
echo "ifg commit: $(git rev-parse HEAD)"
echo "E2E scenario: ${scenario:-baseline}"
if [[ -n "$(git status --porcelain)" ]]; then echo 'ifg worktree: modified'; else echo 'ifg worktree: clean'; fi
for ((i=0; i<30; i++)); do
    if health=$(curl -fsS --max-time 2 "$url/health" 2>/dev/null); then break; fi
    sleep 1
done
if [[ -z "${health:-}" ]]; then
    echo 'IronForge failed to become healthy' >&2
    docker logs "$container" >&2 || true
    exit 1
fi
echo "IronForge health: $health"
# A second instance has a distinct signing secret, port, and data directory.
unset IFG_E2E_URL_2 IRONFORGE_PAT
if [[ "$scenario" == --auth-refresh ]]; then
    printf 'IRONFORGE_JWT_SECRET=%s\n' "$(openssl rand -hex 32)" > "$tmp/second.env"
    second=$(docker run -d -p 127.0.0.1::8080 --env-file "$tmp/second.env" \
        --tmpfs /data:rw,exec,mode=1777 "$image")
    second_port=$(docker port "$second" 8080/tcp | sed -n 's/^127\.0\.0\.1://p')
    [[ "$second_port" =~ ^[0-9]+$ && "$second_port" != "$port" ]] || exit 1
    export IFG_E2E_URL_2="http://127.0.0.1:$second_port"
    curl -fsS --max-time 3 --retry 12 --retry-delay 1 --retry-connrefused \
        "$IFG_E2E_URL_2/health" > /dev/null
    echo 'Second isolated IronForge instance ready'
fi
# Never reuse a PAT intended for an existing installation.
if [[ "$scenario" == --repo-ops ]]; then
    env -u IFG_E2E_PAT IFG_E2E_URL="$url" IFG_E2E_INTERNAL_URL="http://127.0.0.1:8080" bash scripts/e2e.sh "$scenario"
else
    env -u IFG_E2E_PAT IFG_E2E_URL="$url" bash scripts/e2e.sh "$scenario"
fi
