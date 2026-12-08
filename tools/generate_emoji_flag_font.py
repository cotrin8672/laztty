# /// script
# requires-python = ">=3.11"
# dependencies = ["fonttools==4.69.1"]
# ///
"""Regenerate the embedded flag font from Noto Emoji v2.047.

Download the pinned Noto-COLRv1.ttf from the URL in --help, then run
uv run --script tools/generate_emoji_flag_font.py path/to/Noto-COLRv1.ttf.
See Noto-Emoji-LICENSE.txt for copyright and provenance.
"""

import argparse
from hashlib import sha256
from io import BytesIO
from pathlib import Path

from fontTools import subset
from fontTools.ttLib import TTFont

ROOT = Path(__file__).resolve().parents[1]
REVISION = "22e564626297b4df0a40570ad81d6c05cc7c38bd"
SOURCE = f"https://raw.githubusercontent.com/googlefonts/noto-emoji/{REVISION}/fonts/Noto-COLRv1.ttf"
SOURCE_SHA256 = "23549f29b5ad741fcb4c025b8dc44652ff0f459892467ebcccec1e6bbe839b44"
OUTPUT = ROOT / "crates" / "terminal-render" / "assets" / "laztty-emoji-flags.ttf"
FAMILY = "Laztty Emoji Flags"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path, help=f"Unmodified font downloaded from {SOURCE}")
    parser.add_argument("--output", type=Path, default=OUTPUT)
    args = parser.parse_args()

    data = args.source.read_bytes()
    if sha256(data).hexdigest() != SOURCE_SHA256:
        parser.error(f"source font does not match {SOURCE}")
    font = TTFont(BytesIO(data), recalcTimestamp=False)

    # Keep all regional indicators and tag characters. GSUB closure preserves the flag sequences.
    codepoints = {*range(0x1F1E6, 0x1F200), 0x1F3F4, *range(0xE0020, 0xE0080)}
    options = subset.Options(
        layout_features=["*"],
        name_IDs=["*"],
        name_languages=["*"],
        hinting=False,
        drop_tables=[*subset.Options().drop_tables, "vhea", "vmtx"],
    )
    flags = subset.Subsetter(options=options)
    flags.populate(unicodes=codepoints)
    flags.subset(font)

    renamed = {
        1: FAMILY,
        3: f"{FAMILY};{REVISION}",
        4: FAMILY,
        6: "LazttyEmojiFlags",
        7: "",
        16: FAMILY,
        18: FAMILY,
        21: FAMILY,
    }
    for record in font["name"].names:
        if record.nameID in renamed:
            record.string = renamed[record.nameID]

    args.output.parent.mkdir(parents=True, exist_ok=True)
    font.save(args.output)


if __name__ == "__main__":
    main()
