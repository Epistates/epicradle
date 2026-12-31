"""Run every independent native readiness check, including after a failure."""
import argparse
import json
import subprocess
import tempfile
from pathlib import Path


def run(*args):
    print("+", *args, flush=True)
    result = subprocess.run(args, stdout=subprocess.PIPE, text=True, check=False)
    print(result.stdout, flush=True)
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--hosted", action="store_true",
                        help="Allow Cargo to fetch dependencies for hosted CI")
    parser.add_argument("--with-must", action="store_true",
                        help="Also test an optional local build supporting must context")
    args = parser.parse_args()
    flags = ["--locked"]
    if not args.hosted:
        flags.append("--offline")
    failures = []
    with tempfile.TemporaryDirectory() as data:
        result = run("cargo", "run", *flags, "-p", "epicradle", "--",
                     "--workspace", data, "--data-dir", str(Path(data) / "store"),
                     "doctor", "--require-sandbox", "--verify-blobs", "--json")
        try:
            report = json.loads(result.stdout)
        except json.JSONDecodeError:
            report = None
        if result.returncode or not isinstance(report, dict) or report.get("sandbox_ready") is not True:
            failures.append("doctor")

    checks = [
        ("epicradle", ["--test", "acp_client"], "external_acp_worker_is_read_only"),
        ("epicradle-sandbox", ["--test", "argv_runs"], "loopback_egress_policy"),
        ("epicradle-sandbox", ["--test", "argv_runs"], "selected_cache_folder_is_writable_and_its_sibling_is_read_only"),
        ("epicradle-mcp-server", ["--test", "mcp_server"], "http_requires_a_valid_bearer_token_and_serves_tools"),
        ("epicradle-tasks", ["--lib"], "the_real_just_dump_parses"),
    ]
    if args.with_must:
        checks.extend([
            ("epicradle-tasks", ["--lib"], "the_real_must_list_parses"),
            ("epicradle-runtime", ["--lib"], "a_task_its_file_calls_read_only_runs_unasked_and_cannot_write"),
        ])
    for package, target, test in checks:
        result = run("cargo", "test", *flags, "-p", package, *target, test, "--", "--ignored", "--color", "never")
        # Cargo exits successfully when a stale filter matches zero tests.
        if result.returncode or "test result: ok. 1 passed;" not in result.stdout:
            failures.append(test)
    if failures:
        raise SystemExit("Failed native checks: " + ", ".join(failures))


if __name__ == "__main__":
    main()
