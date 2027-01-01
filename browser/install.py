#!/usr/bin/env python3
"""Register the LinuxIDM native messaging host for the current user."""
import argparse
import base64
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[1]
HOME = Path.home()
CONFIG = Path(os.environ.get("XDG_CONFIG_HOME") or HOME / ".config")
HOST = "org.linuxidm.browser"
DESCRIPTION = "LinuxIDM download queue"
DEST = HOME / ".local/lib/linuxidm/linuxidm-browser"
BROWSERS = {
    "chrome": CONFIG / "google-chrome/NativeMessagingHosts",
    "chromium": CONFIG / "chromium/NativeMessagingHosts",
    "brave": CONFIG / "BraveSoftware/Brave-Browser/NativeMessagingHosts",
    "firefox": HOME / ".mozilla/native-messaging-hosts",
}


def manifest(browser):
    extension = json.loads((ROOT / "browser/extension/manifest.json").read_text())
    data = dict(name=HOST, description=DESCRIPTION, type="stdio", path=str(DEST))
    if browser == "firefox":
        data["allowed_extensions"] = [extension["browser_specific_settings"]["gecko"]["id"]]
    else:
        digest = hashlib.sha256(base64.b64decode(extension["key"])).hexdigest()[:32]
        extension_id = digest.translate(str.maketrans("0123456789abcdef", "abcdefghijklmnop"))
        data["allowed_origins"] = [f"chrome-extension://{extension_id}/"]
    return data


def write(path, source, mode):
    path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=path.parent) as tmp:
        staged = Path(tmp) / path.name
        if isinstance(source, Path):
            shutil.copyfile(source, staged)
        else:
            staged.write_text(json.dumps(source, indent=2) + "\n")
        staged.chmod(mode)
        staged.replace(path)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--browser", action="append", choices=BROWSERS, help="Repeat to select several. Default is all four.")
    parser.add_argument("--uninstall", action="store_true")
    parser.add_argument("--binary", type=Path, help="Use a prebuilt host instead of building with Cargo.")
    args = parser.parse_args()
    if os.geteuid() == 0:
        parser.error("Run as your regular desktop user, without sudo.")
    paths = {b: folder / (HOST + ".json") for b, folder in BROWSERS.items()}
    selected = args.browser or list(paths)
    for b in selected:
        path = paths[b]
        if path.is_symlink() or (path.exists() and json.loads(path.read_text()).get("path") != str(DEST)):
            parser.error(f"Refusing to change an unrelated registration at {path}")
    if args.uninstall:
        for b in selected:
            paths[b].unlink(missing_ok=True)
        if not any(p.exists() for p in paths.values()):
            DEST.unlink(missing_ok=True)
        return
    if not args.binary:
        subprocess.run(["cargo", "build", "--locked", "--release", "--bin", "linuxidm-browser",
                        "--target-dir", str(ROOT / "engine/target")], cwd=ROOT / "engine", check=True)
    write(DEST, args.binary or ROOT / "engine/target/release/linuxidm-browser", 0o700)
    for b in selected:
        write(paths[b], manifest(b), 0o600)
        print(f"Registered {b} at {paths[b]}")
    print("Load the extension from", ROOT / "browser/extension")


if __name__ == "__main__":
    main()
