# /// script
# requires-python = ">=3.11"
# dependencies = ["nanoemoji==0.16.0", "ninja==1.13.0"]
# ///
"""Regenerate the terminal's U+10F000 and U+10F001 glyphs from the app icon SVGs."""

import os
from pathlib import Path
import shutil
import subprocess
from tempfile import TemporaryDirectory

from picosvg.svg import SVG


ROOT = Path(__file__).resolve().parents[1]
ARTWORK = ROOT / "crates" / "laztty" / "assets"
OUTPUT = ROOT / "crates" / "terminal-render" / "assets" / "laztty-night-blue.ttf"


def write_centered_artwork(source: Path, destination: Path):
    artwork = SVG.parse(source).topicosvg()
    bounds = artwork.bounding_box()
    if bounds is None:
        raise ValueError(f"No paths in {source}")
    side = max(bounds.w, bounds.h) * 1.04
    left = bounds.x + (bounds.w - side) / 2
    top = bounds.y + (bounds.h - side) / 2
    artwork.svg_root.set("viewBox", f"{left:.3f} {top:.3f} {side:.3f} {side:.3f}")
    destination.write_text(artwork.tostring(), encoding="utf-8")


def main():
    with TemporaryDirectory(prefix="laztty-night-blue-") as directory:
        work = Path(directory)
        with_background = "emoji_u10f000.svg"
        foreground = "emoji_u10f001.svg"
        write_centered_artwork(ARTWORK / "laztty.svg", work / with_background)
        write_centered_artwork(ARTWORK / "laztty-foreground.svg", work / foreground)
        # Allow cap-height artwork while keeping the square advance in font units.
        subprocess.run(
            [
                "nanoemoji", "--color_format=glyf_colr_1", "--family=Laztty Night Blue",
                f"--output_file={OUTPUT.name}", "--upem=1024", "--width=800",
                "--ascender=740", "--descender=-60", with_background, foreground,
            ],
            cwd=work,
            env=dict(os.environ, SOURCE_DATE_EPOCH="0"),
            check=True,
        )
        shutil.copyfile(work / "build" / OUTPUT.name, OUTPUT)


if __name__ == "__main__":
    main()
