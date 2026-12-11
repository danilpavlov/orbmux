"""Run a complete offline exchange, or prepare configs for a real pair of hosts."""

import argparse
import json
import secrets
import shutil
import socket
import subprocess
import sys
import tempfile
import time
from contextlib import ExitStack
from pathlib import Path


EXAMPLES = Path(__file__).resolve().parent
ROOT = EXAMPLES.parent
FINDING = "test_checkout failed: expected 200, got 503."
GOAL = "Find out which test failed on buildbox and summarize the evidence."


def prepare(directory, ports, codex=False):
    directory.mkdir(mode=0o700, parents=True)
    link_token = secrets.token_urlsafe(32)
    hosts = ("devbox", "buildbox")
    threads = ("devbox/investigation", "buildbox/tests")
    configs = []
    for index, host in enumerate(hosts):
        host_dir = directory / host
        host_dir.mkdir(mode=0o700)
        workspace = host_dir / "work"
        workspace.mkdir()
        if host == "buildbox":
            (workspace / "test-report.txt").write_text(FINDING + "\n")
        source = "codex_worker.py" if codex else "report_worker.py"
        shutil.copyfile(EXAMPLES / source, host_dir / "worker.py")
        config = host_dir / "orb.json"
        config.write_text(json.dumps({
            "thread": threads[index], "listen": f"127.0.0.1:{ports[index]}",
            "control_token": secrets.token_urlsafe(32),
            "peer": {"thread": threads[1 - index], "address": f"127.0.0.1:{ports[1 - index]}", "token": link_token},
            "workspace": "work", "worker": ["python3", "../worker.py"],
        }, indent=2) + "\n")
        config.chmod(0o600)
        configs.append(config)
    return configs


def stop(process):
    if process.poll() is None:
        process.terminate()
        try:
            process.wait(timeout=5)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait()


def run_demo(binary, directory):
    with socket.socket() as first, socket.socket() as second:
        first.bind(("127.0.0.1", 0))
        second.bind(("127.0.0.1", 0))
        ports = (first.getsockname()[1], second.getsockname()[1])
    dev, build = prepare(directory, ports)

    def command(config, *args):
        return [str(binary), "--config", str(config), *args]

    def wait_for(process, config, predicate, description):
        deadline = time.monotonic() + 15
        while time.monotonic() < deadline:
            if process.poll() is not None:
                raise RuntimeError(f"{config.parent.name} exited with {process.returncode}")
            result = subprocess.run(command(config, "status"), capture_output=True, text=True, timeout=6)
            if result.returncode == 0:
                state = json.loads(result.stdout)
                if predicate(state):
                    return state
            time.sleep(0.1)
        raise RuntimeError(f"Timed out waiting for {description}")

    with ExitStack() as processes:
        def start(config):
            process = subprocess.Popen(command(config, "serve"))
            processes.callback(stop, process)
            wait_for(process, config, lambda _: True, "orb startup")
            return process

        owner = start(dev)
        subprocess.run(command(dev, "autopilot", GOAL, "--every", "1", "--turns", "4"), check=True)
        wait_for(owner, dev, lambda s: s["outbox"] and s["delivery_error"], "offline delivery attempt")
        print("Devbox kept its question while buildbox was offline.", flush=True)
        stop(owner)

        peer = start(build)
        subprocess.run(command(build, "pause"), check=True)
        owner = start(dev)
        wait_for(peer, build, lambda s: s["paused"] and len(s["inbox"]) == 1, "queued peer input")
        print("The question survived a devbox restart and is queued on the paused buildbox.", flush=True)
        subprocess.run(command(build, "resume"), check=True)

        def reviewed(state):
            return state["needs_you"] and state["needs_you"]["reason"] == "goal_reported"

        final = wait_for(owner, dev, reviewed, "Autopilot's final report")
        build_state = wait_for(peer, build, lambda s: not s["outbox"], "reply receipt")
        assert sum(e["kind"] == "peer_turn" for e in build_state["history"]) == 1
        assert sum(e["kind"] == "scheduled_turn" for e in final["history"]) == 2
        assert sum(e["kind"] == "peer_turn" for e in final["history"]) == 1
        assert FINDING in final["needs_you"]["text"]
        print("Buildbox answered from its own workspace. Devbox used its next scheduled turn to report:")
        print(final["needs_you"]["text"])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--prepare", type=Path, metavar="NEW_DIRECTORY",
                        help="write a reusable pair of host configs on ports 7441 and 7442")
    parser.add_argument("--codex", action="store_true", help="prepare workers that use your installed Codex CLI")
    parser.add_argument("--binary", type=Path, help="run the demo with an already built orbmux")
    args = parser.parse_args()
    if args.prepare:
        for config in prepare(args.prepare, (7441, 7442), args.codex):
            print(config)
        return
    if args.codex:
        parser.error("--codex requires --prepare")
    binary = args.binary
    if binary is None:
        subprocess.run(["cargo", "build", "--locked", "--quiet"], cwd=ROOT, check=True)
        binary = ROOT / "target/debug/orbmux"
    with tempfile.TemporaryDirectory(prefix="orbmux-demo-") as directory:
        run_demo(binary.resolve(), Path(directory) / "pair")


if __name__ == "__main__":
    try:
        main()
    except (OSError, RuntimeError, subprocess.SubprocessError) as error:
        sys.exit(str(error))
