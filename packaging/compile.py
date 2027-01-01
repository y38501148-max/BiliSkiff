"""Build release binaries and remap local source locations in emitted diagnostics."""
import os
import pathlib
import subprocess
import sys

ROOT = pathlib.Path(__file__).resolve().parents[1]


def build(target):
    env = os.environ.copy()
    mappings = {
        ROOT: "/src/biliskiff",
        pathlib.Path(env.get("CARGO_HOME", pathlib.Path.home() / ".cargo")): "/cargo",
        pathlib.Path(env.get("CARGO_TARGET_DIR", ROOT / "target")): "/build",
        pathlib.Path.home(): "/home/builder",
    }
    flags = [f"--remap-path-prefix={k}={v}" for k, v in mappings.items()]
    if target.startswith("x86_64-pc-windows-") and (target != "x86_64-pc-windows-msvc" or sys.platform != "win32"):
        raise SystemExit("Build Windows releases on a Windows host using x86_64-pc-windows-msvc")
    if target.endswith("windows-msvc"):
        flags += ["-Ctarget-feature=+crt-static"]
    env["CARGO_ENCODED_RUSTFLAGS"] = "\x1f".join(flags)
    env["MACOSX_DEPLOYMENT_TARGET"] = "12.0"
    args = ["cargo", "build", "--locked", "--release", "--target", target]
    if target.endswith("apple-darwin"):
        args.extend(["--bin", "biliskiff"])
    subprocess.run(args, cwd=ROOT, env=env, check=True)


if __name__ == "__main__":
    if len(sys.argv) < 2:
        raise SystemExit("Pass one or more Rust target triples")
    for triple in sys.argv[1:]:
        build(triple)
