The `e0b9-*.alpha` fixtures are unmodified alpha coverage from the pre-migration
DirectWrite/Direct2D glyph adapter with installed UDEV Gothic 35NFLG, 11pt.
They were captured offscreen from renderer sources at commit
`48e6c213cbe94688e7a28d605df3e5694d204c95` at
96 DPI (9×18 pixels) and 144 DPI (13×26 pixels), with synthetic bold disabled or
enabled as indicated by the filename. Each file is one tightly packed cell of
8-bit alpha in top-to-bottom row order.

These fixtures independently preserve the font's narrow slash shape and its
layout margins. Swash uses different antialiasing, so the GPU regression allows
a bounded pixel difference while requiring the same adjacent-cell placement.
