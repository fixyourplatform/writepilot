#!/usr/bin/env bash
# Regenerates the fixtures of tests/update.rs with a throwaway key (made here, deleted at the end; never the release
# key). Needs the release signing tool (tools/sign_release.py), which is not part of this repository: the fixtures
# are kept as they are here and are only checked by the tests. Run from anywhere:
# bash crates/core/tests/data/update/make.sh
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
tools="$(git -C "$here" rev-parse --show-toplevel)/tools"
work=$(mktemp -d); trap 'rm -rf "$work"' EXIT
python3 - "$tools" "$work" <<'PY'
import sys
sys.path.insert(0, sys.argv[1])
import sign_release
secret, public = sign_release.new_key()
open(sys.argv[2] + "/k.key", "w").write(secret)
open(sys.argv[2] + "/k.key.pub", "w").write(public)
PY
cp "$work/k.key.pub" "$here/test-key.pub"
cd "$here"
python3 - <<'PY'
import zipfile
def mk(path, entries):
    with zipfile.ZipFile(path, "w", zipfile.ZIP_DEFLATED) as z:
        for name, data in entries:
            z.writestr(zipfile.ZipInfo(name, (2026, 11, 14, 0, 0, 0)), data)
mk("v1.zip", [("WritePilot/writepilot.exe", b"exe v1"), ("WritePilot/writepilot-engine.exe", b"engine v1"),
              ("WritePilot/libs/cpu/ggml.dll", b"dll v1"), ("WritePilot/portable.txt", b"portable\r\n")])
mk("v2.zip", [("WritePilot/writepilot.exe", b"exe v2"), ("WritePilot/writepilot-engine.exe", b"engine v2"),
              ("WritePilot/libs/cpu/ggml.dll", b"dll v2"), ("WritePilot/libs/vulkan/ggml-vulkan.dll", b"vk v2"),
              ("WritePilot/fonts/Inter.ttf", b"font v2"), ("WritePilot/new-in-v2.txt", b"only in v2"),
              ("WritePilot/portable.txt", b"portable\r\n")])
# Not a real installer: tests check its signature and checksum only.
open("v2-setup.exe", "wb").write(b"MZ setup v2")
mk("evil.zip", [("WritePilot/writepilot.exe", b"exe evil"), ("WritePilot/..\\..\\evil.txt", b"outside")])
PY
sign() { python3 "$tools/sign_release.py" --key "$work/k.key" "$@"; }
sign --app-version 0.1.0-20261114-aaaaaaa v1.zip
sign --app-version 0.2.0-20261120-bbbbbbb v2.zip
sign --app-version 0.2.0-20261120-bbbbbbb evil.zip
sign --app-version 0.2.0-20261120-bbbbbbb v2-setup.exe
python3 - <<'PY'
import hashlib, json, os
def plat(z):
    return {"url": "https://goldenllama.lol/writepilot/releases/x/" + z, "signature": open(z + ".sig").read(),
            "sha256": hashlib.sha256(open(z, "rb").read()).hexdigest(), "size": os.path.getsize(z)}
good = {"version": "0.2.0-20261120-bbbbbbb", "build_time": 1800000000, "pub_date": "2027-01-15T08:00:00Z",
        "notes": "Test notes", "platforms": {"windows-x86_64-portable": plat("v2.zip"),
                      "windows-x86_64-setup": plat("v2-setup.exe")}}
open("latest.json", "w").write(json.dumps(good, indent=2) + "\n")
# A forged manifest: the old archive, a build time from the future. Its only signature is the one of latest.json.
forged = dict(good, build_time=4000000000, platforms={"windows-x86_64-portable": plat("v1.zip")})
open("forged.json", "w").write(json.dumps(forged, indent=2) + "\n")
PY
sign latest.json
echo "fixtures written to $here"
