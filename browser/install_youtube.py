#!/usr/bin/env python3
"""Install or update LinuxIDM's optional per-user YouTube helper."""
from pathlib import Path
import os
import shutil
import subprocess
import sys
import venv


def main():
    if os.geteuid() == 0:
        raise SystemExit("Run as your regular desktop user, without sudo.")
    node = shutil.which("node")
    if not node and not shutil.which("deno"):
        raise SystemExit("Install Node.js or Deno first. See YouTube setup in the README.")
    folder = Path.home() / ".local/lib/linuxidm/yt-dlp-env"
    if folder.exists() and not (folder / "pyvenv.cfg").is_file():
        raise SystemExit(f"Expected a Python virtual environment at {folder}")
    if not folder.exists():
        venv.create(folder, with_pip=False)
    tools = folder / "bin"
    subprocess.run([sys.executable, "-m", "pip", "--python", tools / "python",
                    "install", "--upgrade", "--only-binary=:all:", "yt-dlp[default]"], check=True)
    # Native messaging hosts start with the browser's PATH, often without nvm.
    if node:
        link = tools / "node"
        if link.is_symlink():
            link.unlink()
        link.symlink_to(Path(node).resolve())
    subprocess.run([tools / "yt-dlp", "--ignore-config", "--version"], check=True)


if __name__ == "__main__":
    main()
