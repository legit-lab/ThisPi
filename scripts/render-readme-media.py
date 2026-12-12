#!/usr/bin/env python3
"""Render ThisPi README PNG screenshots, animated GIF, and social preview from HTML."""

from __future__ import annotations

import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path
from urllib.parse import urlencode

REPO_ROOT = Path(__file__).resolve().parent.parent
ASSETS_DIR = REPO_ROOT / "docs" / "assets"
TUI_HTML = ASSETS_DIR / "tui-preview.html"

CHROME_CANDIDATES = [
    r"C:\Program Files\Google\Chrome\Application\chrome.exe",
    r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
    r"C:\Program Files\Microsoft\Edge\Application\msedge.exe",
    "google-chrome",
    "chromium",
    "chromium-browser",
]

SOCIAL_HTML = """<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8" />
<style>
  * { box-sizing: border-box; }
  html, body {
    margin: 0; padding: 0;
    width: 1280px; height: 640px;
    background: #121116;
    color: #e6e4ea;
    font-family: "JetBrainsMono Nerd Font", "Cascadia Mono", "Consolas", monospace;
    overflow: hidden;
  }
  .canvas {
    width: 1280px; height: 640px;
    padding: 64px 76px;
    display: flex;
    flex-direction: column;
    justify-content: space-between;
    position: relative;
    background:
      radial-gradient(640px 320px at 84% 78%, rgba(222, 94, 40, 0.14), transparent 72%),
      radial-gradient(480px 260px at 14% 18%, rgba(195, 135, 220, 0.08), transparent 70%),
      #121116;
  }
  .top {
    display: flex;
    align-items: center;
    justify-content: space-between;
  }
  .brand {
    display: flex;
    align-items: center;
    gap: 20px;
  }
  .brand svg {
    width: 68px;
    height: 68px;
  }
  .wordmark {
    font-size: 46px;
    font-weight: 700;
    letter-spacing: -1px;
  }
  .w-this { color: #de5e28; }
  .w-pi { color: #e6984f; }
  .badge {
    font-size: 16px;
    color: #a6a8b2;
    border: 1px solid #2e2f3c;
    background: #181820;
    padding: 8px 16px;
    border-radius: 6px;
  }
  .middle {
    max-width: 900px;
  }
  .headline {
    font-size: 38px;
    font-weight: 700;
    line-height: 1.24;
    color: #f0eff4;
    margin: 0 0 18px 0;
    letter-spacing: -0.5px;
  }
  .sub {
    font-size: 20px;
    line-height: 1.5;
    color: #9e9fa9;
    margin: 0;
  }
  .bottom {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 16px;
    border-top: 1px solid #262733;
    padding-top: 22px;
    font-size: 14px;
    color: #828592;
    white-space: nowrap;
  }
  .pills {
    display: flex;
    gap: 10px;
    flex-shrink: 0;
  }
  .pill {
    padding: 5px 11px;
    border: 1px solid #2d2e3b;
    background: #17171f;
    color: #c8c7d0;
    border-radius: 4px;
    white-space: nowrap;
  }
  .pill span { color: #de5e28; }
</style>
</head>
<body>
  <div class="canvas">
    <div class="top">
      <div class="brand">
        <svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 800 800">
          <path fill="#DE5E28" d="M165.29 165.29H517.36V400H400V282.65H165.29Z"/>
          <path fill="#A33B1A" d="M165.29 282.65H282.65V400H400V517.36H282.65V634.72H165.29Z"/>
          <path fill="#E6984F" d="M517.36 400H634.72V634.72H517.36Z"/>
        </svg>
        <div class="wordmark"><span class="w-this">This</span><span class="w-pi">Pi</span></div>
      </div>
      <div class="badge">native rust · single binary</div>
    </div>

    <div class="middle">
      <h1 class="headline">Rust port of the pi coding agent harness.</h1>
      <p class="sub">Compatible with upstream ~/.pi/agent sessions and JSON protocols, with native in-process Swarm, prompt-cache CompactV2, MCP, and fullscreen TUI.</p>
    </div>

    <div class="bottom">
      <div class="pills">
        <div class="pill"><span>/swarm</span></div>
        <div class="pill"><span>/compactv2</span></div>
        <div class="pill"><span>/todos</span> &amp; sidebar</div>
        <div class="pill"><span>rpc</span> · json · acp</div>
      </div>
      <div>Built on yannelli/pi-rust · earendil-works/pi</div>
    </div>
  </div>
</body>
</html>
"""


def find_chrome() -> str:
    for candidate in CHROME_CANDIDATES:
        if Path(candidate).is_file():
            return candidate
        resolved = shutil.which(candidate)
        if resolved:
            return resolved
    raise RuntimeError("No Chrome/Chromium/Edge binary found for headless capture.")


def capture_png(chrome: str, url: str, out_path: Path, width: int, height: int) -> None:
    out_path.unlink(missing_ok=True)
    last_err = "unknown error"
    for attempt in range(3):
        profile_dir = Path(tempfile.mkdtemp(prefix=f"thispi-chrome-{attempt}-"))
        try:
            cmd = [
                chrome,
                "--headless=new",
                f"--user-data-dir={profile_dir}",
                "--disable-gpu",
                "--disable-extensions",
                "--hide-scrollbars",
                "--no-sandbox",
                "--no-first-run",
                "--no-default-browser-check",
                "--force-device-scale-factor=1",
                f"--window-size={width},{height}",
                f"--screenshot={out_path}",
                url,
            ]
            proc = subprocess.run(cmd, capture_output=True, text=True, check=False, timeout=30)
            if proc.returncode != 0:
                last_err = proc.stderr.strip() or f"exit={proc.returncode}"
                continue
            # On Windows, Chrome's launcher returns before the headless child finishes flushing the PNG.
            deadline = time.monotonic() + 15.0
            stable_size = -1
            while time.monotonic() < deadline:
                if out_path.is_file():
                    size = out_path.stat().st_size
                    if size > 0 and size == stable_size:
                        return
                    stable_size = size
                time.sleep(0.12)
            last_err = f"timed out waiting for {out_path.name}"
        finally:
            shutil.rmtree(profile_dir, ignore_errors=True)
    raise RuntimeError(f"Chrome capture failed for {out_path.name}: {last_err}")


def main() -> int:
    chrome = find_chrome()
    ffmpeg = shutil.which("ffmpeg")
    if not ffmpeg:
        raise RuntimeError("ffmpeg not found on PATH.")

    base_url = TUI_HTML.resolve().as_uri()

    # 1. Static README screenshots (1280x740)
    static_shots = [
        ("thispi-workspace.png", {"capture": "1", "scene": "workspace"}),
        ("thispi-swarm.png", {"capture": "1", "scene": "swarm"}),
        ("thispi-compactv2.png", {"capture": "1", "scene": "compactv2"}),
    ]
    for filename, query in static_shots:
        out = ASSETS_DIR / filename
        capture_png(chrome, f"{base_url}?{urlencode(query)}", out, 1280, 740)
        print(f"wrote {out.relative_to(REPO_ROOT)} ({out.stat().st_size:,} bytes)")

    # 2. Animated demo GIF (1140x660, 9 storyboard frames with readable dwell times)
    storyboard = [
        (0, 2.0),  # typing /swarm
        (1, 1.5),  # spawning workers
        (2, 2.2),  # workers active + waiting on board
        (3, 2.5),  # live @parser inspector
        (4, 2.5),  # live shared Board view
        (5, 2.7),  # live Narrator Overview view
        (6, 1.8),  # typing /compactv2
        (7, 1.6),  # CompactV2 running
        (8, 3.2),  # CompactV2 result + status
    ]

    with tempfile.TemporaryDirectory(prefix="thispi-media-") as tmp:
        tmp_dir = Path(tmp)
        concat_lines: list[str] = []
        last_frame: Path | None = None
        for idx, (step, duration) in enumerate(storyboard):
            frame_path = tmp_dir / f"frame_{idx:02d}.png"
            url = f"{base_url}?{urlencode({'capture': '1', 'demo_step': str(step)})}"
            capture_png(chrome, url, frame_path, 1140, 660)
            concat_lines.append(f"file '{frame_path.as_posix()}'")
            concat_lines.append(f"duration {duration:.2f}")
            last_frame = frame_path
        if last_frame is not None:
            concat_lines.append(f"file '{last_frame.as_posix()}'")

        concat_file = tmp_dir / "frames.txt"
        concat_file.write_text("\n".join(concat_lines) + "\n", encoding="utf-8")
        palette_path = tmp_dir / "palette.png"
        gif_out = ASSETS_DIR / "thispi-demo.gif"

        subprocess.run(
            [
                ffmpeg,
                "-y",
                "-f",
                "concat",
                "-safe",
                "0",
                "-i",
                str(concat_file),
                "-vf",
                "palettegen=max_colors=192:stats_mode=full",
                str(palette_path),
            ],
            check=True,
            capture_output=True,
        )
        subprocess.run(
            [
                ffmpeg,
                "-y",
                "-f",
                "concat",
                "-safe",
                "0",
                "-i",
                str(concat_file),
                "-i",
                str(palette_path),
                "-lavfi",
                "paletteuse=dither=none:diff_mode=rectangle",
                "-loop",
                "0",
                str(gif_out),
            ],
            check=True,
            capture_output=True,
        )
        print(f"wrote {gif_out.relative_to(REPO_ROOT)} ({gif_out.stat().st_size:,} bytes)")

        # 3. Clean ThisPi social preview (1280x640)
        social_html = tmp_dir / "social.html"
        social_html.write_text(SOCIAL_HTML, encoding="utf-8")
        social_out = ASSETS_DIR / "social-preview.png"
        capture_png(chrome, social_html.resolve().as_uri(), social_out, 1280, 640)
        print(f"wrote {social_out.relative_to(REPO_ROOT)} ({social_out.stat().st_size:,} bytes)")

    return 0


if __name__ == "__main__":
    sys.exit(main())
