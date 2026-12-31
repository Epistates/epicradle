#!/usr/bin/python3 -I
"""Example epiCradle v1 adapter for offline commands using a trusted sibling srt."""
import json
import os
from pathlib import Path
import sys
import tempfile


def main():
    if sys.argv[1:] == ["--epicradle-sandbox-v1"]:
        request = json.load(sys.stdin)
        if (request["jsonrpc"], request["method"], request["params"]["version"]) != (
            "2.0", "sandbox.capabilities", 1
        ):
            raise SystemExit("Unsupported handshake")
        capabilities = {
            "read_only": True,
            "workspace_write": True,
            "extra_write_roots": True,
            "deny_network": True,
            "unrestricted_network": False,
            "domain_filter": False,
        }
        print(json.dumps({"jsonrpc": "2.0", "id": request["id"],
                          "result": {"version": 1, "capabilities": capabilities}}))
        return

    if len(sys.argv) < 5 or sys.argv[1] != "--epicradle-exec-v1" or sys.argv[3] != "--":
        raise SystemExit("Expected a epiCradle v1 launch")
    request = json.loads(sys.argv[2])
    if (request["version"] != 1 or request["cwd"] != os.getcwd()
            or request["mode"] not in ("read_only", "workspace_write")
            or request["egress"] != {"allow_network": False, "allowed_domains": []}):
        raise SystemExit("Unsupported launch policy")

    # This example delegates enforcement to SRT. Never run the payload directly.
    runtime = Path(__file__).resolve().with_name("srt").resolve(strict=True)
    fs = request["filesystem"]
    for name in ("allow_write", "deny_write", "deny_read"):
        for path in fs[name]:
            if not os.path.isabs(path) or any(c in path for c in "*?[]{}\\$!"):
                raise SystemExit("Expected literal absolute paths")
    for path in fs["allow_write"]:
        if runtime.is_relative_to(path):
            raise SystemExit("Runtime must be outside writable roots")
    settings = {
        "network": {"allowedDomains": [], "deniedDomains": [], "strictAllowlist": True},
        "filesystem": {"allowWrite": fs["allow_write"], "denyWrite": fs["deny_write"],
                       "allowRead": [], "denyRead": fs["deny_read"]},
    }
    with tempfile.TemporaryFile(mode="w+", encoding="utf-8") as policy:
        json.dump(settings, policy)
        policy.seek(0)
        os.set_inheritable(policy.fileno(), True)
        os.execv(runtime, [str(runtime), "--settings", f"/dev/fd/{policy.fileno()}",
                           "--", *sys.argv[4:]])


if __name__ == "__main__":
    main()
