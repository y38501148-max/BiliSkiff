"""Assemble release archives on macOS. Inputs are the compiled Rust binaries and media/dist."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import zipfile

ROOT = Path(__file__).resolve().parents[1]
WIN = "x86_64-pc-windows-msvc"
ARM = "aarch64-apple-darwin"
INTEL = "x86_64-apple-darwin"
SDK_VERSION = "1.0.3800.47"
SDK_SUM = "56c9f26bdd07916a2d1949fb58a5c7e434dfa1173577dca879206050c4e718db"


def fetch(path, url):
    if not path.is_file():
        subprocess.run(["curl", "--proto", "=https", "-fsSL", "--retry", "3", url, "-o", path],
                       check=True)
    return path


def third_party(triple, out, cache):
    meta = subprocess.check_output(["cargo", "metadata", "--locked", "--format-version", "1",
                                    "--filter-platform", triple], cwd=ROOT)
    notices = {}
    for package in json.loads(meta)["packages"]:
        if not package["source"]:
            continue
        source = Path(package["manifest_path"]).parent
        files = sorted(f for f in source.iterdir() if f.is_file() and f.name.lower()
                       .startswith(("licen", "notice", "copying", "copyright", "unlicense")))
        if not files:
            repo = package["repository"]
            if repo not in {"https://github.com/madsmtm/objc2", "https://github.com/DoumanAsh/clipboard-win",
                            "https://github.com/wravery/webview2-rs"}:
                raise ValueError("Missing license for " + package["name"])
            commit = json.loads((source / ".cargo_vcs_info.json").read_bytes())["git"]["sha1"]
            name = "LICENSE.md" if repo.endswith("objc2") else "LICENSE"
            url = repo.replace("github.com", "raw.githubusercontent.com") + "/" + commit + "/" + name
            files.append(fetch(cache / (commit + ".txt"), url))
        body = "\n\n".join(f.read_text(encoding="utf-8", errors="replace").strip() for f in files)
        if package["repository"] == "https://github.com/madsmtm/objc2":
            body += "\n\nCopyright (c) " + ", ".join(a.split(" <")[0] for a in package["authors"])
            body += " and contributors\n" + (ROOT / "packaging" / "objc2-MIT.txt").read_text()
        label = "{} {} ({})".format(package["name"], package["version"], package["license"])
        notices.setdefault(body, []).append(label)
        if package["name"] == "webview2-com-sys":
            loader = (source / "x64/WebView2Loader.dll").read_bytes()
    target = out / "licenses"
    with (target / "Rust-dependencies.txt").open("w", encoding="utf-8") as f:
        for body, names in notices.items():
            f.write("\n".join(names) + "\n\n" + body + "\n\n" + "-" * 72 + "\n\n")
    if triple == WIN:
        sdk = fetch(cache / "webview2.nupkg",
                    f"https://api.nuget.org/v3-flatcontainer/microsoft.web.webview2/{SDK_VERSION}/"
                    f"microsoft.web.webview2.{SDK_VERSION}.nupkg")
        if hashlib.sha256(sdk.read_bytes()).hexdigest() != SDK_SUM:
            raise ValueError("WebView2 package checksum mismatch")
        with zipfile.ZipFile(sdk) as f:
            if loader != f.read("runtimes/win-x64/native/WebView2Loader.dll"):
                raise ValueError("WebView2 loader does not match the SDK")
            (out / "WebView2Loader.dll").write_bytes(loader)
            for filename in ["LICENSE.txt", "NOTICE.txt"]:
                (target / ("WebView2-" + filename)).write_bytes(f.read(filename))


def icon(root, output):
    iconset = root / "BiliSkiff.iconset"
    iconset.mkdir()
    png = root / "icon.png"
    subprocess.run(["sips", "-s", "format", "png", ROOT / "ui/icon.svg",
                    "-z", "1024", "1024", "--out", png], check=True)
    for size in (16, 32, 128, 256, 512):
        for scale in (1, 2):
            n = size * scale
            px = round(n * 0.82)
            filename = f"icon_{size}x{size}" + ("@2x" if scale == 2 else "") + ".png"
            subprocess.run(["magick", png, "-resize", f"{px}x{px}", "-gravity", "center",
                            "-background", "none", "-extent", f"{n}x{n}", "-strip",
                            iconset / filename], check=True)
    subprocess.run(["iconutil", "-c", "icns", iconset, "-o", output], check=True)


def sign(path):
    subprocess.run(["codesign", "--force", "--sign", "-", "--timestamp=none", path], check=True)


def mac(stage, out, target, media):
    app = out / "BiliSkiff.app"
    bin_dir = app / "Contents/MacOS"
    resources = app / "Contents/Resources"
    bin_dir.mkdir(parents=True)
    resources.mkdir()
    icon(stage, resources / "BiliSkiff.icns")
    shutil.copyfile(ROOT / "packaging/Info.plist", app / "Contents/Info.plist")
    subprocess.run(["lipo", "-create", target / ARM / "release/biliskiff",
                    target / INTEL / "release/biliskiff", "-output", bin_dir / "biliskiff"], check=True)
    for tool in ("ffmpeg", "ffprobe"):
        shutil.copy2(media / "macos-universal2" / tool, bin_dir / tool)
    for binary in bin_dir.iterdir():
        subprocess.run(["lipo", binary, "-verify_arch", "arm64", "x86_64"], check=True)
        sign(binary)
    sign(app)
    subprocess.run(["codesign", "--verify", "--deep", "--strict", app], check=True)
    # Exercise the host's native slice. Running the Intel slice on Apple silicon
    # would trigger Rosetta and its macOS compatibility alert.
    subprocess.run([bin_dir / "biliskiff", "doctor"], check=True)


def windows(out, target, media):
    release = target / WIN / "release"
    shutil.copy2(release / "biliskiff-gui.exe", out / "BiliSkiff.exe")
    shutil.copy2(release / "biliskiff.exe", out / "biliskiff-cli.exe")
    for tool in ("ffmpeg.exe", "ffprobe.exe"):
        shutil.copy2(media / "windows-x64" / tool, out / tool)


def package(work, platform):
    target = Path(os.environ.get("CARGO_TARGET_DIR", work / "target"))
    media = work / "media/dist"
    cache = work / "third-party"
    cache.mkdir(exist_ok=True)
    dist = work / "dist"
    dist.mkdir(exist_ok=True)
    archive = dist / f"BiliSkiff-{platform}.zip"
    with tempfile.TemporaryDirectory(dir=work) as tmp:
        stage = Path(tmp)
        out = stage / "BiliSkiff"
        shutil.copytree(media / "licenses", out / "licenses", ignore=shutil.ignore_patterns(".DS_Store"))
        shutil.copyfile(ROOT / "README.md", out / "README.md")
        if platform == "Windows-x64":
            windows(out, target, media)
            third_party(WIN, out, cache)
        else:
            mac(stage, out, target, media)
            third_party(ARM, out, cache)
        with zipfile.ZipFile(stage / archive.name, "w", zipfile.ZIP_DEFLATED, compresslevel=7) as f:
            for path in sorted(out.rglob("*")):
                if not path.is_file() or path.name == ".DS_Store":
                    continue
                if path.is_symlink():
                    raise ValueError("Unexpected symlink")
                f.write(path, path.relative_to(stage))
        with zipfile.ZipFile(stage / archive.name) as f:
            if f.testzip():
                raise ValueError("Archive CRC mismatch")
        (stage / archive.name).replace(archive)
    return hashlib.sha256(archive.read_bytes()).hexdigest() + "  " + archive.name


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("build_directory", type=Path)
    work = parser.parse_args().build_directory.resolve()
    sums = [package(work, name) for name in ("Windows-x64", "macOS-universal")]
    (work / "dist/SHA256SUMS.txt").write_text("\n".join(sums) + "\n", encoding="ascii")
    print(*sums, sep="\n")
