"""Disposable Docker fixtures for project, grant and CI integration tests."""

import base64
import json
import os
import secrets
import signal
import socket
import subprocess as sp
import sys
import tempfile
import time
import urllib.request
from contextlib import ExitStack
from datetime import datetime, timedelta, timezone
from pathlib import Path


def output(*args, **kwargs):
    return sp.check_output(args, **kwargs).decode().strip()


def launch(stack, *args):
    cid = output("docker", "run", "-d", *args)
    stack.callback(sp.run, ["docker", "rm", "-fv", cid], stdout=sp.DEVNULL)
    return cid


def request(url, body=None, token=None):
    headers = {"Content-Type": "application/json"}
    if token:
        headers["Authorization"] = "Bearer " + token
    req = urllib.request.Request(url, json.dumps(body).encode() if body else None, headers)
    with urllib.request.build_opener(urllib.request.ProxyHandler({})).open(req, timeout=5) as response:
        return response.read()


def setup_signers(directory, env, url):
    entries = "version = 1\n"
    for name in ("initial", "rotation"):
        key = directory / (name + ".pem")
        sp.run(["openssl", "genpkey", "-algorithm", "ED25519", "-out", key], check=True)
        der = sp.check_output(["openssl", "pkey", "-in", key, "-pubout", "-outform", "DER"])
        public = base64.b64encode(der[-32:]).decode()
        entries += f'\n[[signer]]\nissuer = "{url}"\npublic_key = "{public}"\n'
        (directory / (name + ".toml")).write_text(entries)
    env.update(
        IFG_E2E_PROVENANCE_TRUST_FILE=str(directory / "initial.toml"),
        IFG_E2E_PROVENANCE_ROTATION_KEY_FILE=str(directory / "rotation.pem"),
        IFG_E2E_PROVENANCE_OVERLAP_TRUST_FILE=str(directory / "rotation.toml"),
    )


def start_runner(stack, image, network, url, runner_url, name):
    # The first user on the empty disposable instance is its administrator.
    admin = json.loads(request(url + "/api/v1/users/register", {
        "username": "runner_admin", "email": "admin@example.invalid",
        "password": secrets.token_hex(12) + "Q7!" + secrets.token_hex(12),
    }))
    runner = json.loads(request(url + "/api/v1/runners/register", {
        "name": name, "labels": ["ubuntu-latest", "linux"],
    }, admin["token"]))
    cid = launch(stack, "--name", name, "--network", network, "--no-healthcheck",
                 "--label", "ifg-p2-scopes=disposable", image, "sh", "-ec",
                 'while [ ! -s /tmp/ready ]; do sleep 0.2; done; '
                 'exec ironforge-runner run --allow-host-execution --server "$1" '
                 '--runner-id "$2" --token "$(cat /tmp/ready)"',
                 "runner", runner_url, str(runner["id"]))
    write_file(cid, "/tmp/ready", runner["token"].encode())


def write_file(cid, path, data):
    sp.run(["docker", "exec", "-i", cid, "sh", "-ec",
            'umask 077; mkdir -p "$(dirname "$1")"; cat > "$1.tmp"; mv "$1.tmp" "$1"',
            "write", path], input=data, check=True)


def run(image, scenario, external, stack, directory):
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    url = f"http://127.0.0.1:{port}"
    env = {k: v for k, v in os.environ.items()
           if not k.startswith(("IFG_E2E_", "IRONFORGE_"))}
    env.update(IFG_E2E_URL=url, IFG_E2E_BUILD_COMMIT=os.environ["IFG_E2E_BUILD_COMMIT"],
               RUST_TEST_THREADS="1")
    env.pop("IFG_QUERY_FILTERS_RESTART_CONTAINER", None)
    env.pop("TEAM_REVIEW_TEST_LEGACY", None)
    env.pop("CARGO_BIN_EXE_ifg", None)
    if "IFG_E2E_BINARY" in os.environ:
        env["IFG_E2E_BINARY"] = os.environ["IFG_E2E_BINARY"]
    if os.getenv("IFG_E2E_ISOLATE_CARGO") == "1":
        env["IFG_E2E_ISOLATE_CARGO"] = "1"
    suffix = secrets.token_hex(8)
    name = "ifg-p2-" + scenario[2:] + "-e2e-" + suffix
    internal = port
    options = []
    flags = []
    if scenario in ("--org-projects", "--issue-lifecycle"):
        internal = 8080
        env["IFG_E2E_CONTAINER"] = name
        options += ["--label", "dev.ironforge.test=ifg-p2-" + scenario[2:]]
    elif scenario in ("--issue-artifacts", "--artifact-lifecycle"):
        internal = 8080
        name = "ifg-p2-artifacts-e2e-" + suffix
        env["IFG_E2E_ARTIFACT_CONTAINER"] = name
    elif scenario == "--recovery":
        name = "ifg-p1-recovery-e2e-" + suffix
        env["IFG_E2E_CONTAINER"] = name
    elif scenario == "--query-filters":
        options += ["--label", "com.openai.ifg.query-filters-test=true"]
        env["IFG_QUERY_FILTERS_RESTART_CONTAINER"] = name
    elif scenario in ("--cli-automation", "--run-compat"):
        mode = "external" if external else "embedded"
        if os.getenv("IFG_E2E_DEBUG_RUNNER") == "legacy":
            mode = "legacy"
        env["IFG_E2E_DEBUG_RUNNER"] = mode
    elif scenario == "--org-grants":
        now = datetime.now(timezone.utc).replace(microsecond=0)
        env["IFG_E2E_GRANT_EXPIRES_AT"] = (now + timedelta(days=2)).isoformat()
        env["IFG_E2E_GRANT_NARROW_EXPIRES_AT"] = (now + timedelta(days=1)).isoformat()
    elif scenario == "--ci-scopes":
        name = "ifg-p2-b-server-" + suffix
        options += ["--label", "ifg-p2-scopes=disposable"]
        env["IFG_E2E_SCOPES_CONTAINER"] = name
    elif scenario == "--build-provenance":
        options += ["--label", "ifg.test=build-provenance-d", "-e",
                    "IRONFORGE_BUILD_PROVENANCE_SIGNING_KEY_FILE=/data/config/build.pem"]
        env["IFG_E2E_PROVENANCE_CONTAINER"] = name
        env["IFG_E2E_PROVENANCE_RUNNER"] = "external" if external else "embedded"
        setup_signers(directory, env, url)
    elif scenario not in ("--pr-review-flow", "--project-lifecycle", "--repo-merge-policy",
                          "--release-targets", "--project-presentation", "--list-query",
                          "--pr-desk", "--repo-tools", "--owner-search", "--issue-artifacts",
                          "--issue-develop", "--cache-key", "--script-compat", "--issue-pr-inputs",
                          "--exact-search", "--team-review", "--numeric-projects", "--repo-governance"):
        raise ValueError(scenario)

    if scenario in ("--ci-scopes", "--build-provenance", "--cli-automation", "--cache-key", "--run-compat"):
        flags.append("--external-runners" if external else "--allow-host-execution")
    # The scopes test restarts the server while the runner stays up.
    # A private bridge keeps its DNS name stable across that restart.
    # Provenance uploads instead need the canonical loopback URL.
    bridge = None
    if external and scenario == "--ci-scopes":
        bridge = "ifg-scopes-" + suffix
        output("docker", "network", "create", bridge)
        stack.callback(sp.run, ["docker", "network", "rm", bridge], stdout=sp.DEVNULL)
        options += ["--network", bridge, "--network-alias", "forge"]
    secret_env = directory / "server.env"
    secret_env.write_text("IRONFORGE_JWT_SECRET=" + secrets.token_hex(40) + "\n")
    cid = launch(stack, "--name", name, "-p", f"127.0.0.1:{port}:{internal}",
                 "--health-cmd", f"curl -fsS http://127.0.0.1:{internal}/health",
                 "-v", "/data", "--env-file", str(secret_env), *options, image,
                 "sh", "-ec", 'while [ ! -s /data/config/server.toml ]; do sleep 0.2; done; exec "$@"',
                 "serve", "ironforge", "serve", "--config", "/data/config/server.toml",
                 "--http-addr", f"0.0.0.0:{internal}", "--ssh-addr", "0.0.0.0:2222",
                 "--repo-root", "/data/repos", "--db-url", "sqlite:///data/ironforge.db?mode=rwc",
                 *flags)
    if scenario == "--build-provenance":
        write_file(cid, "/data/config/build.pem", (directory / "initial.pem").read_bytes())
    write_file(cid, "/data/config/server.toml", f'external_url = "{url}"\n'.encode())
    for _ in range(60):
        try:
            request(url + "/health")
            break
        except OSError:
            time.sleep(0.5)
    else:
        raise RuntimeError("disposable IronForge did not become healthy")
    if external:
        runner = "ifg-p2-b-runner-" + suffix
        start_runner(stack, image, bridge or "container:" + cid, url,
                     f"http://forge:{internal}" if bridge else url, runner)
        if scenario == "--ci-scopes":
            env["IFG_E2E_SCOPES_RUNNER"] = runner
    print("E2E scenario:", scenario, "external" if external else "default", flush=True)
    return sp.call(["bash", "scripts/e2e.sh", scenario], env=env)


def main(image, scenario):
    os.umask(0o077)
    print("IronForge image:", output("docker", "image", "inspect", image, "--format", "{{.Id}}"))
    print("ifg commit:", output("git", "rev-parse", "HEAD"))
    print("ifg worktree:", "modified" if output("git", "status", "--porcelain") else "clean")
    modes = (False, True) if scenario in ("--ci-scopes", "--build-provenance", "--cli-automation", "--cache-key", "--run-compat") else (False,)
    if scenario == "--cli-automation" and os.getenv("IFG_E2E_DEBUG_RUNNER") == "legacy":
        modes = (False,)
    for external in modes:
        with tempfile.TemporaryDirectory() as tmp, ExitStack() as stack:
            result = run(image, scenario, external, stack, Path(tmp))
            if result:
                return result
    return 0


if __name__ == "__main__":
    signal.signal(signal.SIGTERM, signal.default_int_handler)
    sys.exit(main(*sys.argv[1:]))
