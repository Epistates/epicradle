"""Package a native release build and smoke-test the extracted executable."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile


def output(*args):
    return subprocess.check_output(args, text=True).strip()


def notices(metadata, dest):
    # Preserve upstream texts, including dual-license choices. Some workspace
    # crates keep shared notices above the package directory.
    supplemental = Path("vendor/NOTICES.txt").read_text()
    (dest / "NOTICES.txt").write_text(supplemental)
    index = []
    missing = []
    for pkg in sorted(metadata["packages"], key=lambda p: p["id"]):
        if pkg["id"] in metadata["workspace_members"]:
            continue
        name = f'{pkg["name"]}-{pkg["version"]}'
        root = Path(pkg["manifest_path"]).parent
        files = {f for f in root.iterdir() if f.is_file() and
                 f.name.upper().startswith(("LICENSE", "LICENCE", "NOTICE", "COPYING"))}
        if pkg["license_file"]:
            files.add(root / pkg["license_file"])
        if pkg["source"] and pkg["source"].startswith("git+"):
            for parent in root.parents:
                files.update(f for f in parent.glob("LICENSE*") if f.is_file())
                if (parent / ".git").exists():
                    break
        for path in sorted(files):
            folder = dest / "licenses" / name
            folder.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(path, folder / path.name)
        repo = (pkg["repository"] or "").removesuffix(".git").removeprefix("https://github.com/")
        location = "review upstream"
        if files:
            location = "licenses/" + name
        elif repo and f"\n{repo}\n" in "\n" + supplemental:
            location = "NOTICES.txt"
        elif pkg["license"] in ("Apache-2.0", "MIT OR Apache-2.0"):
            location = "LICENSE-APACHE (Apache-2.0)"
        if location == "review upstream":
            missing.append(name)
            print(f"Missing license text for {name}. Review before distribution.", file=sys.stderr)
        index.append(f'{name}\t{pkg["license"] or "see license file"}\t'
                     f'{pkg["repository"] or pkg["source"] or "vendored"}\t'
                     f'{location}')
    (dest / "THIRD-PARTY.txt").write_text("\n".join(index) + "\n")
    return missing


def prepare_archive_docs(root):
    """Keep source references useful without bundling the Rust checkout."""
    repository = os.getenv("GITHUB_REPOSITORY")
    revision = os.getenv("GITHUB_SHA")
    server = os.getenv("GITHUB_SERVER_URL", "https://github.com")
    source = re.compile(r"\[([^\]]+)\]\((?:\.\./)+((?:crates/|\.github/|Cargo\.)[^)]+)\)")

    def reference(match):
        label, path = match.groups()
        if repository and revision:
            return f"[{label}]({server}/{repository}/blob/{revision}/{path})"
        return f"`{path}`" if label == path else f"{label} (`{path}` in the source tree)"

    for document in root.rglob("*.md"):
        original = document.read_text(encoding="utf-8")
        updated = source.sub(reference, original)
        if updated != original:
            document.write_text(updated, encoding="utf-8")


def archive_entry(entry):
    # Do not expose the build account in a public archive.
    entry.uid = entry.gid = 0
    entry.uname = entry.gname = ""
    return entry


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output-dir", type=Path, default=Path("dist"),
                        help="Directory for the archive and checksum (default: dist)")
    parser.add_argument("--require-sandbox", action="store_true",
                        help="Require native enforcement from the extracted CLI before upload")
    parser.add_argument("--check-notices", action="store_true",
                        help="Check tag and third-party notices without building an archive")
    args = parser.parse_args()
    host = output("rustc", "-vV").split("host: ")[1].splitlines()[0]
    metadata = json.loads(output("cargo", "metadata", "--locked", "--format-version",
                                 "1", "--filter-platform", host))
    root = Path(metadata["workspace_root"]).resolve()
    external = sorted(pkg["name"] for pkg in metadata["packages"]
                      if pkg["source"] is None
                      and not Path(pkg["manifest_path"]).resolve().is_relative_to(root))
    if external:
        raise SystemExit("Release depends on files outside the checkout: " + ", ".join(external))
    version = next(p["version"] for p in metadata["packages"] if p["name"] == "epicradle")
    tag = f"v{version}"
    tagged = os.getenv("GITHUB_REF_TYPE") == "tag"
    if tagged and os.environ["GITHUB_REF_NAME"] != tag:
        raise SystemExit(f"Expected tag {tag}")
    notes = Path("docs/releases") / f"{tag}.md"
    if tagged and (not notes.is_file() or not notes.read_text().strip()):
        raise SystemExit(f"Missing release notes: {notes}")
    if args.check_notices:
        with tempfile.TemporaryDirectory() as tmp:
            if notices(metadata, Path(tmp)):
                raise SystemExit("Resolve missing third-party notices before release")
        return
    name = f"epicradle-{tag}-{host}"
    dist = args.output_dir.resolve()
    dist.mkdir(parents=True, exist_ok=True)
    archive = dist / f"{name}.tar.gz"
    with tempfile.TemporaryDirectory() as tmp:
        candidate = Path(tmp) / archive.name
        root = Path(tmp) / name
        root.mkdir()
        shutil.copy(Path(metadata["target_directory"]) / "release/epicradle", root)
        for path in ["LICENSE", "LICENSE-MIT", "LICENSE-APACHE", "README.md",
                     "CONTRIBUTING.md", "SECURITY.md"]:
            shutil.copy(path, root)
        for path in ["examples/review-changes/SKILL.md",
                     "examples/review-changes/references/checklist.md",
                     "examples/sandbox-provider/provider.py", "docs/PROVIDERS.md",
                     "docs/epicradle-intro.mp4", "docs/intro/poster.jpg",
                     "docs/intro/FEATURES.md",
                     "docs/review.gif", "vendor/README.md", "docs/ARCHITECTURE.md",
                     "docs/CAPABILITIES.md", "docs/GUIDE.md", "docs/OPERATIONS.md",
                     "docs/SANDBOX.md", "docs/WEB_UI.md"]:
            (root / path).parent.mkdir(parents=True, exist_ok=True)
            shutil.copy(path, root / path)
        if notes.is_file():
            shutil.copy(notes, root / "RELEASE_NOTES.md")
        prepare_archive_docs(root)
        if notices(metadata, root):
            raise SystemExit("Resolve missing third-party notices before release")
        with tarfile.open(candidate, "w:gz", compresslevel=6) as tar:
            tar.add(root, arcname=name, filter=archive_entry)
        unpack = Path(tmp) / "unpacked"
        with tarfile.open(candidate) as tar:
            tar.extractall(unpack, filter="data")
        cwd = unpack / name
        exe = cwd / "epicradle"
        if sys.platform == "darwin" and tagged:
            subprocess.run(["codesign", "--verify", "--strict", "--check-notarization", exe],
                           check=True)
        if output(exe, "--version") != f"epicradle {version}":
            raise SystemExit("Packaged version mismatch")
        env = {**os.environ, "EPICRADLE_HOME": str(Path(tmp) / "data")}
        subprocess.run([exe, "--help"], cwd=cwd, env=env, check=True, stdout=subprocess.DEVNULL)
        subprocess.run([exe, "skill", "show", "examples/review-changes/SKILL.md"],
                       cwd=cwd, env=env, check=True, stdout=subprocess.DEVNULL)
        capabilities = json.loads(subprocess.check_output(
            [exe, "sandbox", "capabilities"], cwd=cwd, env=env, text=True))
        expected = {"darwin": "mac_os_seatbelt", "linux": "linux_bubblewrap"}.get(sys.platform)
        if capabilities.get("backend") != expected and (
            args.require_sandbox or capabilities.get("backend") != "env_scrubbed_fallback"
        ):
            raise SystemExit(f"Expected native sandbox provider {expected}")
        if args.require_sandbox:
            check = subprocess.run([exe, "doctor", "--require-sandbox", "--json"],
                                   cwd=cwd, env=env, capture_output=True, text=True, timeout=90)
            if check.returncode:
                raise SystemExit(check.stderr.strip() or "Packaged sandbox check failed")
            report = json.loads(check.stdout)
            if report.get("sandbox_ready") is not True:
                raise SystemExit("Packaged doctor did not confirm native enforcement")
            print("Sandbox probe passed on", host, report["sandbox_backend"])
        digest = hashlib.sha256(candidate.read_bytes()).hexdigest()
        shutil.move(candidate, archive)
    Path(f"{archive}.sha256").write_text(f"{digest}  {archive.name}\n")
    print(archive)


if __name__ == "__main__":
    main()
