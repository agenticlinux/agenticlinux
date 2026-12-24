#!/usr/bin/python3
"""The OS package and installer_data.json from a bootc-installed disk (build.sh).

Usage: pack.py <disk.raw> <m1n1-boot.bin> <image-repository> <output-dir>
"""
import json
import os
import struct
import subprocess
import sys
import tempfile
import urllib.request
import zipfile

# The 16k variants, one installer entry each
DESKTOPS = {
    "kde": "KDE Plasma",
    "gnome": "GNOME",
    "sway": "Sway",
    "cosmic": "COSMIC",
    "xfce": "Xfce",
    "budgie": "Budgie",
    "base": "no desktop",
}
PACKAGE = "agenticlinux-asahi.zip"
ICON = "agenticlinux.icns"
# Minimum root partition: the staged desktop and one update of it
ROOT_SIZE = 30 * 10**9
ESP_TYPE = "C12A7328-F81F-11D2-BA4B-00A0C93EC93B"


def fetch(url):
    request = urllib.request.Request(url, headers={"User-Agent": "agenticlinux-build"})
    with urllib.request.urlopen(request, timeout=60) as response:
        return response.read()


def icns(repo_url):
    """The boot picker's icon: an ICNS file is a list of typed PNGs."""
    body = b""
    for kind, size in ((b"ic07", 128), (b"ic08", 256), (b"ic09", 512)):
        png = fetch(f"{repo_url}/releases/download/assets/agenticlinux-logo-{size}.png")
        body += kind + struct.pack(">I", len(png) + 8) + png
    return b"icns" + struct.pack(">I", len(body) + 8) + body


def partitions(disk):
    out = subprocess.check_output(["sfdisk", "--json", disk])
    table = json.loads(out)["partitiontable"]
    size = table["sectorsize"]
    return [(p["type"].upper(), p["start"] * size, p["size"] * size) for p in table["partitions"]]


def add_tree(package, source, dest):
    """Directory entries too, parents first: the installer only makes those it is given."""
    for path, dirs, files in os.walk(source):
        dirs.sort()
        base = os.path.normpath(os.path.join(dest, os.path.relpath(path, source)))
        package.write(path, base)
        for name in sorted(files):
            package.write(os.path.join(path, name), os.path.join(base, name))


def add_slice(package, name, disk, offset, size):
    info = zipfile.ZipInfo(name)
    info.compress_type = zipfile.ZIP_DEFLATED
    info.file_size = size
    with open(disk, "rb") as source, package.open(info, "w", force_zip64=True) as entry:
        source.seek(offset)
        while size:
            data = source.read(min(size, 1 << 24))
            entry.write(data)
            size -= len(data)


def main():
    disk, boot_bin, repo, out = sys.argv[1:]
    repo_url = os.environ["REPO_URL"]
    parts = partitions(disk)
    (esp,) = [p for p in parts if p[0] == ESP_TYPE]
    root = parts[-1]
    assert root != esp and root[2] <= ROOT_SIZE and root[2] % 4096 == 0
    # see mkfs.xfs
    with open(disk, "rb") as source:
        source.seek(root[1] + 102)  # sb_sectsize
        sector = int.from_bytes(source.read(2), "big")
    assert sector == 4096, f"root.img has {sector}-byte sectors"

    package_path = os.path.join(out, PACKAGE)
    with tempfile.TemporaryDirectory() as tmp, zipfile.ZipFile(
        package_path, "w", zipfile.ZIP_DEFLATED
    ) as package:
        tree = os.path.join(tmp, "esp")
        os.mkdir(tree)
        subprocess.run(
            ["mcopy", "-s", "-i", f"{disk}@@{esp[1]}", "::*", tree],
            check=True,
            env=os.environ | {"MTOOLS_SKIP_CHECK": "1"},
        )
        for desktop in DESKTOPS:
            top = f"esp-{desktop}"
            add_tree(package, tree, top)
            package.mkdir(f"{top}/m1n1")
            package.write(boot_bin, f"{top}/m1n1/boot.bin")
            package.mkdir(f"{top}/agenticlinux")
            package.writestr(f"{top}/agenticlinux/image", f"{repo}:16k-{desktop}\n")
        package.writestr(ICON, icns(repo_url))
        add_slice(package, "root.img", disk, root[1], root[2])

    # GitHub's limit for a release asset
    assert os.path.getsize(package_path) < 2**31, "the package is too large"

    fedora = json.loads(fetch("https://fedora-asahi-remix.org/installer_data_stable.json"))
    firmware = fedora["os_list"][0]["supported_fw"]
    release = dict(
        line.rstrip().split("=", 1) for line in open("/etc/os-release") if "=" in line
    )["VERSION_ID"]
    os_list = [
        {
            "name": f"AgenticLinux {release} with {title}" if desktop != "base"
            else f"AgenticLinux {release}, {title}",
            "default_os_name": f"AgenticLinux {title}" if desktop != "base" else "AgenticLinux",
            "boot_object": "m1n1.bin",
            "next_object": "m1n1/boot.bin",
            "package": PACKAGE,
            "icon": ICON,
            "supported_fw": firmware,
            "partitions": [
                {
                    "name": "EFI",
                    "type": "EFI",
                    "size": "524288000B",
                    "format": "fat",
                    "volume_id": f"0xa9e701{index:02x}",
                    "copy_firmware": True,
                    "copy_installer_data": True,
                    "source": f"esp-{desktop}",
                },
                {
                    "name": "Root",
                    "type": "Linux",
                    "size": f"{ROOT_SIZE // 4096 * 4096}B",
                    "expand": True,
                    "image": "root.img",
                },
            ],
        }
        for index, (desktop, title) in enumerate(DESKTOPS.items())
    ]
    data_path = os.path.join(out, "installer_data.json")
    with open(data_path, "w") as data:
        json.dump({"os_list": os_list}, data, indent=2)
        data.write("\n")

    uid, gid = map(int, os.environ["OWNER"].split(":"))
    for path in (package_path, data_path):
        os.chown(path, uid, gid)


if __name__ == "__main__":
    main()
