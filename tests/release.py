"""Test a release extracted into a directory whose name contains spaces and Unicode."""
import json
import os
import subprocess
import sys
import tempfile
from pathlib import Path

TESTS = Path(__file__).resolve().parent


def run(*args, success=True, timeout=30):
    p = subprocess.run(args, capture_output=True, encoding="utf-8", errors="replace",
                       stdin=subprocess.DEVNULL, timeout=timeout)
    if (p.returncode == 0) != success:
        raise RuntimeError(f"{Path(args[0]).name} returned {p.returncode}: {p.stderr[:260]}")
    return p.stdout


def verify(root, tmp):
    windows = sys.platform == "win32"
    tools = root if windows else root / "BiliSkiff.app/Contents/MacOS"
    binary = tools / ("biliskiff-cli.exe" if windows else "biliskiff")
    ffmpeg = tools / ("ffmpeg.exe" if windows else "ffmpeg")
    ffprobe = tools / ("ffprobe.exe" if windows else "ffprobe")
    assert (root / "README.md").is_file()
    assert (root / "licenses/FFmpeg/COPYING.LGPLv2.1").is_file()
    assert (root / "licenses/Rust-dependencies.txt").stat().st_size > 50000
    if windows:
        assert (tools / "BiliSkiff.exe").is_file()
        assert (root / "licenses/WebView2-LICENSE.txt").is_file()
    os.environ["BILISKIFF_CONFIG_DIR"] = str(tmp / "settings")
    assert "1.0.0" in run(binary, "--version")
    assert "FFprobe" in run(binary, "doctor")
    assert "--ipv6-only" in run(binary, "download", "--help")
    assert "--use-saved" in run(binary, "favorites", "--help")
    run(binary, "info", "https://example.com/invalid", success=False)
    run(binary, "download", "av1", "--threads", "10", success=False)
    run(binary, "info", "av1", "--use-saved", success=False)
    run(binary, "favorites", success=False)
    run(binary, "logout")
    result = tmp / "合并 校验.mp4"
    run(ffmpeg, "-nostdin", "-v", "error", "-xerror", "-i", TESTS / "fixtures/blue.m4s",
        "-i", TESTS / "fixtures/silence.m4s", "-map", "0:v:0", "-map", "1:a:0", "-c", "copy",
        "-movflags", "+faststart", result)
    probe = json.loads(run(ffprobe, "-v", "error", "-show_entries",
                           "stream=codec_type,duration:format=duration", "-of", "json", result))
    assert {s["codec_type"] for s in probe["streams"]} == {"video", "audio"}
    assert 0.95 < float(probe["format"]["duration"]) < 1.15
    run(ffmpeg, "-nostdin", "-v", "error", "-xerror", "-i", result, "-map", "0:v", "-map", "0:a",
        "-f", "null", "-")
    result.write_bytes(result.read_bytes()[:400])
    run(ffmpeg, "-nostdin", "-v", "error", "-xerror", "-i", result, "-f", "null", "-", success=False)
    subprocess.run([sys.executable, TESTS / "mcp_smoke.py", binary, "--window"], check=True,
                   timeout=165)
    print("Release CLI, MCP, remux, probe, decode and corruption checks passed.")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="BiliSkiff 测试 ") as temp:
        verify(Path(sys.argv[1]).resolve(), Path(temp))
