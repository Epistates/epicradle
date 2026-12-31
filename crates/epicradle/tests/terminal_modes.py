"""Exercise Workspace and Raw through the real terminal reader on macOS and Linux."""

import fcntl
import json
import os
import pty
import select
import struct
import subprocess
import sys
import tempfile
import termios
import time


def controlling_terminal():
    os.setsid()
    fcntl.ioctl(0, termios.TIOCSCTTY, 0)


def exercise(binary, start_raw):
    master, slave = pty.openpty()

    def resize(rows):
        size = struct.pack("HHHH", rows, 180, 0, 0)
        fcntl.ioctl(slave, termios.TIOCSWINSZ, size)

    resize(45)
    with tempfile.TemporaryDirectory() as home:
        workspace = os.path.join(home, "project")
        os.mkdir(workspace)
        args = [binary, "--workspace", workspace, "--data-dir", home + "/data"]
        if start_raw:
            args.append("--raw")
        child = subprocess.Popen(
            args, cwd=home, stdin=slave, stdout=slave, stderr=slave,
            env={"HOME": home, "PATH": os.environ["PATH"], "TERM": "xterm-256color"},
            preexec_fn=controlling_terminal,
        )
        pending = bytearray()

        def expect(marker, timeout=5):
            deadline = time.monotonic() + timeout
            while marker not in pending:
                remaining = deadline - time.monotonic()
                if remaining <= 0 or not select.select([master], [], [], remaining)[0]:
                    raise AssertionError(
                        f"Waiting for {marker!r}, exit={child.poll()}, tail={pending[-200:]!r}"
                    )
                pending.extend(os.read(master, 65536))
            end = pending.index(marker) + len(marker)
            output = pending[:end]
            del pending[:end]
            return output

        try:
            if start_raw:
                # Emulate a terminal that ignores the cursor query.
                expect(b"\x1b[6n", 30)
                expect(b"\x1b[45;1H")
                expect(b"[RAW]")
                os.write(master, b"\x07")
            expect("Raw ⌃G".encode(), 30)
            if not start_raw:
                os.write(master, b"/studio office http://127.0.0.1:12345\r")
                expect(b"Updated")
                with open(os.path.join(home, "data", "config.json"), encoding="utf-8") as config:
                    assert json.load(config)["providers"]["lmstudio_servers"]["office"] == "http://127.0.0.1:12345"
                # Keep checkpoints separate from the database and confirm preview is read-only.
                path = os.path.join(workspace, "example.txt")
                with open(path, "w", encoding="utf-8") as example:
                    example.write("original")
                os.write(master, b"/meter\r")
                expect(b"Latest")
                os.write(master, b"/checkpoint baseline\r")
                expect(b"Saved")
                expect(b"/preview")
                with open(path, "w", encoding="utf-8") as example:
                    example.write("edited")
                os.write(master, b"/preview 999\r")
                expect(b"#999")
                expect(b"example.txt")
                with open(path, encoding="utf-8") as example:
                    if example.read() != "edited":
                        raise AssertionError("Preview modified the workspace")
                os.write(master, b"\x0bepicradle doctor\r")
                expect(b"--help")
            # SGR left button down/up over the Raw button in the top right.
            os.write(master, b"\x1b[<0;177;1M\x1b[<0;177;1m")
            expect(b"\x1b[6n")
            # A keystroke arriving before the reply must reach the composer.
            os.write(master, b"Z\x1b[12;1R")
            if b"\x1b[45;1H" in expect(b"[RAW]"):
                raise AssertionError("Cursor reply was lost during mode change")
            expect(b"Z")
            # A multiline paste grows the composer. Removing the newline
            # shrinks it again without switching screens or losing the draft.
            for keys in (b"\x1b[200~\nQ\x1b[201~", b"\x7f\x7f"):
                os.write(master, keys)
                output = expect(b"\x1b[6n")
                os.write(master, b"\x1b[12;1R")
                output += expect(b"[RAW]")
                if b"\x1b[?1049" in output or b"\x1b[2J" in output:
                    raise AssertionError("Composer resize reset the terminal")
                expect(b"Z")
            resize(36)
            expect(b"\x1b[6n")
            os.write(master, b"\x1b[17;2R")
            if b"\x1b[36;1H" in expect(b"[RAW]"):
                raise AssertionError("Cursor reply was lost during resize")
            os.write(master, b"\x07")
            expect("Raw ⌃G".encode())
            os.write(master, b"\x07")
            expect(b"\x1b[6n")
            expect(b"\x1b[36;1H")
            expect(b"[RAW]")
            os.write(master, b"\x03\x03")
            expect(b"\x1b[?2004l")
            # macOS waits for pending TTY output to drain on close.
            deadline = time.monotonic() + 5
            while child.poll() is None and time.monotonic() < deadline:
                if select.select([master], [], [], 0.05)[0]:
                    os.read(master, 65536)
            if child.wait(timeout=5) != 0:
                raise AssertionError(f"Unexpected exit status {child.returncode}")
        finally:
            os.close(slave)
            os.close(master)
            if child.poll() is None:
                child.kill()
                child.wait(timeout=5)


if __name__ == "__main__":
    for raw in (False, True):
        exercise(os.path.abspath(sys.argv[1]), raw)
