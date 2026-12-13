"""Run opt-in SMB tests against an owned disposable loopback server."""

import argparse
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("--faults", action="store_true", help="run only fault-injection tests")
args = parser.parse_args()
root = Path(__file__).resolve().parent
checkout = root.parent.parent
with tempfile.TemporaryDirectory(prefix="arkex-smb-fixture-") as directory:
    project = Path(directory)
    with (project / "server.log").open("w+") as log:
        command = [sys.executable, str(root / "server.py"), str(project)]
        if args.faults:
            command.append("--faults")
        server = subprocess.Popen(command, stdout=subprocess.PIPE, stderr=log, text=True)
        try:
            ready = json.loads(server.stdout.readline())
            env = os.environ | {
                "ARKE_TEST_SMB": f"smb://u@127.0.0.1:{ready['port']}/ArkeX",
                "ARKE_TEST_SMB_PASSWORD": "p",
            }
            expression = "test(smb_fault_)" if args.faults else "test(smb_) & !test(smb_fault_)"
            subprocess.run(
                ["cargo", "nextest", "run", "--locked", "--workspace", "--profile", "ci",
                 "--run-ignored", "only", "--retries", "0", "-E", expression],
                cwd=checkout, env=env, check=True, timeout=180,
            )
        finally:
            server.terminate()
            try:
                server.wait(timeout=5)
            except subprocess.TimeoutExpired:
                server.kill()
                server.wait()
print("SMB fixture stopped and removed")
