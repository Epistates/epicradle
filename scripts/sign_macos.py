"""Sign a release CLI on an isolated macOS runner, then submit it to Apple."""
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile


def run(*args):
    # Never include command arguments (which can contain passwords) in errors.
    result = subprocess.run(args, capture_output=True, text=True)
    if result.returncode:
        if args[0] == "codesign":
            sys.stderr.buffer.write(result.stderr)
        raise SystemExit(f"{Path(args[0]).name} {args[1]} failed (exit {result.returncode})")
    return result.stdout


def main():
    names = ("APPLE_DEVELOPER_ID", "APPLE_ID", "APPLE_ID_PASSWORD", "APPLE_TEAM_ID")
    config = {name: os.environ.pop(name, "") for name in names}
    missing = [name for name in names if not config[name]]
    if missing:
        raise SystemExit("Missing signing variables: " + ", ".join(missing))
    team = config["APPLE_TEAM_ID"]
    if not re.fullmatch(r"[A-Z0-9]{10}", team):
        raise SystemExit("Invalid Apple team ID")
    exe = Path("target/release/epicradle").resolve(strict=True)
    with tempfile.TemporaryDirectory(dir=os.environ["RUNNER_TEMP"]) as tmp:
        # The pinned Apple action imports the identity into the runner's search list.
        run("codesign", "--force", "--sign", config["APPLE_DEVELOPER_ID"],
            "--identifier", "dev.epicradle.cli", "--options", "runtime", "--timestamp", exe)

        # Require a Developer ID Application certificate from the expected team.
        requirement = ('anchor apple generic and certificate 1[field.1.2.840.113635.100.6.2.6] '
                       'exists and certificate leaf[field.1.2.840.113635.100.6.1.13] exists '
                       f'and certificate leaf[subject.OU] = "{team}"')
        run("codesign", "--verify", "--strict", "-R=" + requirement, exe)
        archive = Path(tmp) / "epicradle.zip"
        run("ditto", "-c", "-k", "--keepParent", exe, archive)
        result = json.loads(run("xcrun", "notarytool", "submit", archive,
                                "--apple-id", config["APPLE_ID"], "--team-id", team,
                                "--password", config["APPLE_ID_PASSWORD"],
                                "--wait", "--timeout", "30m", "--output-format", "json"))
        print("Apple notarization", result["id"], result["status"])
        if result["status"] != "Accepted":
            sys.exit("Apple did not accept the signed executable")


if __name__ == "__main__":
    main()
