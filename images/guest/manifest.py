#!/usr/bin/env python3
"""Write and verify the guest image manifest.

    manifest.py create OUT --pins pins.env --playwright-lock playwright/package-lock.json \
        --mise-lock mise/package-lock.json --kernel-version 6.12.x-cloud-amd64 \
        --daemon fixture
    manifest.py create OUT ... --daemon guestd --daemon-version 0.1.0 \
        --daemon-sha256 HEX
    manifest.py verify OUT/manifest.json [--sha256 HEX]

create reads the artifacts in OUT (vmlinuz, initrd.img, rootfs.ext4 and
packages.lock) and the Playwright and mise lockfiles, and writes
OUT/manifest.json and OUT/SHA256SUMS. verify recomputes every digest and, given --sha256, checks the manifest's own digest
too. Hoot runs the same checks in `hoot check` (src/sandbox/readiness.rs).

The output depends only on its inputs, so two builds from the same pins give
the same manifest.
"""

import argparse
import hashlib
import json
import os
import re
import sys

SCHEMA = 1
ARTIFACTS = {
    "kernel": "vmlinuz",
    "initrd": "initrd.img",
    "rootfs": "rootfs.ext4",
    "packages": "packages.lock",
}
# The runtime versions a reader of the manifest most often needs, by the
# Debian package that provides each.
RUNTIMES = {
    "python": "python3",
    "node": "nodejs",
    "git": "git",
    "ripgrep": "ripgrep",
    "chromium": "chromium",
    "bash": "bash",
    "coreutils": "coreutils",
    "gcc": "gcc",
    "g++": "g++",
    "make": "make",
    "build-essential": "build-essential",
}
# The npm package that carries the image's pinned mise binary.
MISE_PACKAGE = "node_modules/@jdxcode/mise-linux-x64"
# The root is found by its fixed UUID, so the order of the virtio disks does
# not matter. The host appends hoot.mode=smoke for the smoke test.
KERNEL_CMDLINE = "console=hvc0 root=UUID={uuid} rootfstype=ext4 ro init=/usr/lib/hoot/init panic=-1 quiet"
DIGEST = re.compile(r"^[0-9a-f]{64}$")
# Every package in packages.lock is "name<TAB>version".
LOCK_LINE = re.compile(r"^([a-z0-9][a-z0-9+.-]*)(?::[a-z0-9]+)?\t(\S+)$")


def sha256(path):
    digest = hashlib.sha256()
    with open(path, "rb") as f:
        for block in iter(lambda: f.read(1 << 20), b""):
            digest.update(block)
    return digest.hexdigest()


def read_pins(path):
    pins = {}
    with open(path) as f:
        for number, line in enumerate(f, 1):
            line = line.strip()
            if not line or line.startswith("#"):
                continue
            key, sep, value = line.partition("=")
            if not sep or not re.fullmatch(r"[A-Z][A-Z0-9_]*", key):
                raise SystemExit(f"{path}:{number}: expected KEY=value")
            pins[key] = value
    return pins


def read_lock(path):
    packages = {}
    with open(path) as f:
        for number, line in enumerate(f, 1):
            match = LOCK_LINE.match(line.rstrip("\n"))
            if not match:
                raise SystemExit(f"{path}:{number}: expected 'package<TAB>version'")
            packages[match.group(1)] = match.group(2)
    return packages


def artifact(out, name):
    path = os.path.join(out, name)
    if not os.path.isfile(path) or os.path.islink(path):
        raise SystemExit(f"missing artifact {path}")
    return {"file": name, "sha256": sha256(path), "size": os.path.getsize(path)}


def create(args):
    pins = read_pins(args.pins)
    packages = read_lock(os.path.join(args.out, ARTIFACTS["packages"]))
    with open(args.playwright_lock) as f:
        playwright = json.load(f)["packages"]["node_modules/playwright-core"]["version"]
    with open(args.mise_lock) as f:
        mise = json.load(f)["packages"][MISE_PACKAGE]
    if not mise.get("version") or not str(mise.get("integrity", "")).startswith("sha512-"):
        raise SystemExit(f"{args.mise_lock} must pin {MISE_PACKAGE} with a sha512 integrity")
    missing = [pkg for pkg in RUNTIMES.values() if pkg not in packages]
    if missing:
        raise SystemExit(f"packages.lock lacks {', '.join(missing)}")
    if args.daemon == "guestd":
        if not args.daemon_version or not DIGEST.match(args.daemon_sha256 or ""):
            raise SystemExit("--daemon guestd needs --daemon-version and --daemon-sha256")
        daemon = {
            "kind": "guestd",
            "path": "/usr/libexec/hoot/hoot-guestd",
            "version": args.daemon_version,
            "sha256": args.daemon_sha256,
        }
    else:
        daemon = {"kind": "fixture", "path": "/usr/libexec/hoot/guestd-fixture"}
    rootfs = artifact(args.out, ARTIFACTS["rootfs"])
    rootfs.update({"format": "raw", "filesystem": "ext4", "uuid": pins["ROOTFS_UUID"]})
    kernel = artifact(args.out, ARTIFACTS["kernel"])
    kernel.update({"version": args.kernel_version, "cmdline": KERNEL_CMDLINE.format(uuid=pins["ROOTFS_UUID"])})
    manifest = {
        "schema": SCHEMA,
        "image": {
            "name": pins["IMAGE_NAME"],
            "version": pins["IMAGE_VERSION"],
            "debian_suite": pins["DEBIAN_SUITE"],
            "debian_snapshot": pins["DEBIAN_SNAPSHOT"],
            "source_date_epoch": int(pins["SOURCE_DATE_EPOCH"]),
        },
        "kernel": kernel,
        "initrd": artifact(args.out, ARTIFACTS["initrd"]),
        "rootfs": rootfs,
        "packages": artifact(args.out, ARTIFACTS["packages"]),
        "daemon": daemon,
        "runtimes": {name: packages[pkg] for name, pkg in RUNTIMES.items()} | {"playwright": playwright, "mise": mise["version"]},
        "requirements": {"qemu_min": pins["QEMU_MIN"], "sandbox_uid": int(pins["SANDBOX_UID"])},
    }
    text = json.dumps(manifest, indent=2, sort_keys=True) + "\n"
    with open(os.path.join(args.out, "manifest.json"), "w") as f:
        f.write(text)
    sums = [(manifest[key]["sha256"], manifest[key]["file"]) for key in ARTIFACTS]
    sums.append((hashlib.sha256(text.encode()).hexdigest(), "manifest.json"))
    with open(os.path.join(args.out, "SHA256SUMS"), "w") as f:
        f.writelines(f"{digest}  {name}\n" for digest, name in sorted(sums, key=lambda s: s[1]))
    print(f"manifest.json sha256 {sums[-1][0]}")


def verify(args):
    """Fail on the first problem, with a reason an operator can act on."""
    with open(args.manifest, "rb") as f:
        raw = f.read()
    if args.sha256 and hashlib.sha256(raw).hexdigest() != args.sha256.lower():
        raise SystemExit("manifest.json digest differs from the published one")
    manifest = json.loads(raw)
    if manifest.get("schema") != SCHEMA:
        raise SystemExit(f"unsupported manifest schema {manifest.get('schema')!r}")
    base = os.path.dirname(os.path.abspath(args.manifest))
    for key, name in ARTIFACTS.items():
        entry = manifest[key]
        if entry["file"] != name:
            raise SystemExit(f"{key} must be the file {name}")
        path = os.path.join(base, name)
        if not os.path.isfile(path) or os.path.islink(path):
            raise SystemExit(f"{key}: {name} is missing")
        if os.path.getsize(path) != entry["size"]:
            raise SystemExit(f"{key}: {name} has the wrong size")
        if sha256(path) != entry["sha256"]:
            raise SystemExit(f"{key}: {name} digest differs from the manifest")
    if manifest["daemon"]["kind"] == "fixture":
        print("warning: this image carries the development fixture, not hoot-guestd; not for a pilot")
    print(f"{manifest['image']['name']} {manifest['image']['version']}: all artifacts match")


def main(argv):
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    sub = parser.add_subparsers(dest="command", required=True)
    c = sub.add_parser("create")
    c.add_argument("out")
    c.add_argument("--pins", required=True)
    c.add_argument("--playwright-lock", required=True)
    c.add_argument("--mise-lock", required=True)
    c.add_argument("--kernel-version", required=True)
    c.add_argument("--daemon", choices=("fixture", "guestd"), required=True)
    c.add_argument("--daemon-version")
    c.add_argument("--daemon-sha256")
    v = sub.add_parser("verify")
    v.add_argument("manifest")
    v.add_argument("--sha256")
    args = parser.parse_args(argv)
    (create if args.command == "create" else verify)(args)


if __name__ == "__main__":
    main(sys.argv[1:])
