"""Tests for manifest.py. Run: python3 -I -m unittest discover -s images/guest/tests"""

import json
import os
import shutil
import subprocess
import sys
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
GUEST = os.path.dirname(HERE)
TOOL = os.path.join(GUEST, "manifest.py")

# Example versions only. A real build records what the snapshot served.
LOCK = """bash\t5.2.37-2
build-essential\t12.12
chromium\t143.0.7499.40-1~deb13u1
coreutils\t9.7-3
g++\t4:14.2.0-1
gcc\t4:14.2.0-1
git\t1:2.47.3-0+deb13u1
linux-image-6.12.57+deb13-cloud-amd64\t6.12.57-1
make\t4.4.1-2
nodejs\t20.19.2+dfsg-1
python3\t3.13.5-1
ripgrep\t14.1.1-1+b4
"""


def make_artifacts(out, lock=LOCK):
    for name in ("vmlinuz", "initrd.img", "rootfs.ext4"):
        with open(os.path.join(out, name), "wb") as f:
            f.write(f"placeholder {name}\n".encode())
    with open(os.path.join(out, "packages.lock"), "w") as f:
        f.write(lock)


def tool(*args):
    return subprocess.run([sys.executable, "-I", TOOL, *args], capture_output=True, text=True)


def create(out, *extra, mise_lock=os.path.join(GUEST, "mise", "package-lock.json")):
    return tool(
        "create",
        out,
        "--pins",
        os.path.join(GUEST, "pins.env"),
        "--playwright-lock",
        os.path.join(GUEST, "playwright", "package-lock.json"),
        "--mise-lock",
        mise_lock,
        "--kernel-version",
        "6.12.57+deb13-cloud-amd64",
        *extra,
    )


class ManifestTest(unittest.TestCase):
    def setUp(self):
        self.out = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, self.out)
        make_artifacts(self.out)

    def manifest(self):
        with open(os.path.join(self.out, "manifest.json")) as f:
            return json.load(f)

    def test_create_records_digests_versions_and_pins(self):
        done = create(self.out, "--daemon", "fixture")
        self.assertEqual(done.returncode, 0, done.stderr)
        m = self.manifest()
        self.assertEqual(m["schema"], 1)
        self.assertEqual(m["image"]["debian_suite"], "trixie")
        self.assertEqual(m["runtimes"]["python"], "3.13.5-1")
        self.assertEqual(m["runtimes"]["playwright"], "1.66.1")
        with open(os.path.join(GUEST, "mise", "package-lock.json")) as f:
            mise = json.load(f)["packages"]["node_modules/@jdxcode/mise-linux-x64"]
        self.assertEqual(m["runtimes"]["mise"], mise["version"])
        self.assertTrue(mise["integrity"].startswith("sha512-"))
        self.assertEqual(m["runtimes"]["build-essential"], "12.12")
        self.assertEqual(m["runtimes"]["g++"], "4:14.2.0-1")
        self.assertEqual(m["daemon"]["kind"], "fixture")
        self.assertIn("root=UUID=" + m["rootfs"]["uuid"], m["kernel"]["cmdline"])
        self.assertEqual(m["rootfs"]["size"], len(b"placeholder rootfs.ext4\n"))
        sums = subprocess.run(["sha256sum", "-c", "SHA256SUMS"], cwd=self.out, capture_output=True, text=True)
        self.assertEqual(sums.returncode, 0, sums.stdout + sums.stderr)

    def test_create_is_deterministic(self):
        create(self.out, "--daemon", "fixture")
        first = open(os.path.join(self.out, "manifest.json"), "rb").read()
        os.remove(os.path.join(self.out, "manifest.json"))
        create(self.out, "--daemon", "fixture")
        self.assertEqual(first, open(os.path.join(self.out, "manifest.json"), "rb").read())

    def test_verify_checks_pinned_digest_and_every_artifact(self):
        create(self.out, "--daemon", "guestd", "--daemon-version", "0.1.0", "--daemon-sha256", "a" * 64)
        path = os.path.join(self.out, "manifest.json")
        digest = subprocess.run(["sha256sum", path], capture_output=True, text=True).stdout.split()[0]
        done = tool("verify", path, "--sha256", digest)
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertNotIn("fixture", done.stdout)
        self.assertIn("published one", tool("verify", path, "--sha256", "0" * 64).stderr)

        with open(os.path.join(self.out, "rootfs.ext4"), "wb") as f:
            f.write(b"PLACEHOLDER rootfs.ext4\n")
        done = tool("verify", path)
        self.assertNotEqual(done.returncode, 0)
        self.assertIn("rootfs: rootfs.ext4 digest differs", done.stderr)

        os.remove(os.path.join(self.out, "initrd.img"))
        self.assertIn("initrd: initrd.img is missing", tool("verify", path).stderr)

    def test_fixture_is_announced_on_verify(self):
        create(self.out, "--daemon", "fixture")
        done = tool("verify", os.path.join(self.out, "manifest.json"))
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertIn("not for a pilot", done.stdout)

    def test_guestd_needs_version_and_digest(self):
        done = create(self.out, "--daemon", "guestd", "--daemon-version", "0.1.0")
        self.assertNotEqual(done.returncode, 0)
        self.assertIn("--daemon-sha256", done.stderr)

    def test_missing_runtime_package_fails(self):
        make_artifacts(self.out, LOCK.replace("nodejs\t20.19.2+dfsg-1\n", ""))
        done = create(self.out, "--daemon", "fixture")
        self.assertNotEqual(done.returncode, 0)
        self.assertIn("nodejs", done.stderr)

    def test_mise_must_be_pinned_with_an_integrity(self):
        with open(os.path.join(GUEST, "mise", "package-lock.json")) as f:
            lock = json.load(f)
        del lock["packages"]["node_modules/@jdxcode/mise-linux-x64"]["integrity"]
        path = os.path.join(self.out, "mise-lock.json")
        with open(path, "w") as f:
            json.dump(lock, f)
        done = create(self.out, "--daemon", "fixture", mise_lock=path)
        self.assertNotEqual(done.returncode, 0)
        self.assertIn("sha512 integrity", done.stderr)

    def test_build_essential_is_required(self):
        make_artifacts(self.out, LOCK.replace("build-essential\t12.12\n", ""))
        done = create(self.out, "--daemon", "fixture")
        self.assertNotEqual(done.returncode, 0)
        self.assertIn("build-essential", done.stderr)

    def test_example_manifest_has_the_same_shape(self):
        create(self.out, "--daemon", "guestd", "--daemon-version", "0.1.0", "--daemon-sha256", "a" * 64)
        with open(os.path.join(GUEST, "manifest.example.json")) as f:
            example = json.load(f)

        def shape(value):
            if isinstance(value, dict):
                return {k: shape(v) for k, v in value.items()}
            return type(value).__name__

        self.assertEqual(shape(example), shape(self.manifest()))


class ScriptsTest(unittest.TestCase):
    def test_shell_scripts_parse(self):
        scripts = ["build.sh", "customize.sh", "boot-smoke.sh", "rootfs/usr/lib/hoot/init", "rootfs/usr/lib/hoot/run", "rootfs/usr/libexec/hoot/guestd-fixture"]
        for script in scripts:
            done = subprocess.run(["sh", "-n", os.path.join(GUEST, script)], capture_output=True, text=True)
            self.assertEqual(done.returncode, 0, f"{script}: {done.stderr}")

    def test_smoke_compiles(self):
        with open(os.path.join(GUEST, "rootfs/usr/lib/hoot/smoke")) as f:
            compile(f.read(), "smoke", "exec")


if __name__ == "__main__":
    unittest.main()
