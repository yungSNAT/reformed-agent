"""Validate download, copy the DMG app into a disposable Applications folder and verify the copy."""

import hashlib
import plistlib
import re
import subprocess  # nosec B404 - Native tests require direct process control

APP = "Reformed Agent Desktop.app"
BUNDLE = "dev.yungsnat.reformed-desktop"
STABLE = ("0.25.11", "b2c1722a67c9a3452c7d3529f2932032a24d34166870d6adcc79e3aade8d70b9")
REHEARSAL = {
    "arm64": "1047862e9f18b346dd38525b018327856d30ea79dc972dad16c1685fbb196c03",
    "x86_64": "0194cd73299d0d150fe7775c84d330ffc517cabe8824cdbb2762efa2e5930ec0",
}
EXECUTABLES = ("reformed-desktop", "reformed")


def require(ok, detail):
    if not ok:
        raise RuntimeError(detail)


def version(text):
    require(re.fullmatch(r"(?:0|[1-9][0-9]*)(?:\.(?:0|[1-9][0-9]*)){2}", text), "Bad version")
    return tuple(map(int, text.split(".")))


def plan(args):
    require(re.fullmatch("[0-9a-f]{64}", args.sha256), "Expected a pinned SHA-256")
    require(bool(args.prior) == (args.case != "fresh"), "Wrong baseline for this case")
    if version(args.version) <= version(STABLE[0]):
        require(
            args.case == "fresh"
            and args.version == "0.25.3"
            and args.sha256 == REHEARSAL[args.arch],
            "Not newer than v0.25.11",
        )
    if args.case == "upgrade":
        require(args.arch == "arm64", "v0.25.11 has no confirmed Intel DMG")
        return STABLE
    if args.case == "preview-migration":
        require(args.arch == "x86_64", "Preview baseline is for Intel only")
        return "0.25.3", REHEARSAL["x86_64"]
    return None


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def verify_dmg(path, expected):
    require(path.is_file() and not path.is_symlink(), "Expected a regular DMG")
    require(digest(path) == expected, "DMG digest mismatch")


def files(app):
    require(app.is_dir() and not app.is_symlink(), "Missing app")
    found = {}
    for item in app.rglob("*"):
        require(not item.is_symlink(), "Unexpected symlink in app")
        if not item.is_dir():
            require(item.is_file(), "Unexpected file in app")
            found[str(item.relative_to(app))] = digest(item)
    return found


def check_copy(app, arch, expected, options):
    info = plistlib.loads((app / "Contents/Info.plist").read_bytes())
    for key, value in {
        "CFBundleIdentifier": BUNDLE,
        "CFBundleExecutable": EXECUTABLES[0],
        "CFBundleShortVersionString": expected,
        "CFBundleVersion": expected,
        "CFBundlePackageType": "APPL",
    }.items():
        require(info.get(key) == value, f"Bad {key}")
    for resource in ("LICENSE", "NOTICE", "UPSTREAM_ATTRIBUTION.md", "icon.icns"):
        require((app / "Contents/Resources" / resource).stat().st_size, f"Missing {resource}")
    for name in EXECUTABLES:
        exe = app / "Contents/MacOS" / name
        require(exe.stat().st_mode & 0o111, f"Not executable: {name}")
        result = subprocess.run(["/usr/bin/lipo", "-archs", exe], check=True, **options)  # nosec B603
        require(result.stdout.strip() == arch, f"Wrong architecture: {name}")


def install(home, env, arch, dmg, expected, pinned, record):
    verify_dmg(dmg, pinned)
    options = {"cwd": home, "env": env, "timeout": 75, "capture_output": True, "text": True}
    subprocess.run(["/usr/bin/hdiutil", "verify", dmg], check=True, **options)  # nosec B603
    record("verified-dmg", version=expected, sha256=pinned, bytes=dmg.stat().st_size)
    mount = home / ("mounted-" + expected)
    mount.mkdir()
    target = home / "Applications" / APP
    subprocess.run(  # nosec B603 - Read-only mount of the verified DMG
        ["/usr/bin/hdiutil", "attach", "-readonly", "-nobrowse", "-mountpoint", mount, dmg],
        check=True,
        **options,
    )
    try:
        source = mount / APP
        original = files(source)
        check_copy(source, arch, expected, options)
        if target.exists():
            target.rename(home / "previous.app")
        subprocess.run(["/usr/bin/ditto", source, target], check=True, **options)  # nosec B603
        require(files(target) == original, "Installed app differs from DMG")
    finally:
        subprocess.run(["/usr/bin/hdiutil", "detach", mount], check=True, **options)  # nosec B603
    check_copy(target, arch, expected, options)
    binaries = target / "Contents/MacOS"
    record(
        "installed",
        version=expected,
        architecture=arch,
        binaries={name: digest(binaries / name) for name in EXECUTABLES},
    )
    return binaries


def assess(binaries, env, record):
    """Keep browser trust evidence separate from the normal LaunchServices test."""
    bundle = binaries.parents[1]
    options = {"env": env, "capture_output": True, "timeout": 65}
    signature = subprocess.run(  # nosec B603 - Assess the installed bundle
        ["/usr/bin/codesign", "--verify", "--deep", "--strict", bundle], check=False, **options
    )
    record("signature", exit=signature.returncode, accepted=signature.returncode == 0)
    trust = subprocess.run(  # nosec B603 - Record the system policy decision
        ["/usr/sbin/spctl", "--assess", "--type", "execute", bundle], check=False, **options
    )
    record("gatekeeper", exit=trust.returncode, accepted=trust.returncode == 0)
