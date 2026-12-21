"""Score Orzma screenshots against a separately painted 4-cell by 1-cell grid marker."""


def complete_placements(samples, cells):
    """Return matching, fully projected pixel rectangles; a first colored pixel isn't a page."""
    column, row, columns, rows = cells
    placements = {}
    for label, (marker, page) in samples.items():
        if not marker or not page:
            return None
        left, top, right, bottom = marker
        cw, remainder = divmod(right - left, 4)
        ch = bottom - top
        if remainder or cw <= 0 or ch <= 0:
            return None
        x, y = left + cw * column, top + ch * row
        if page != (x, y, x + cw * columns, y + ch * rows):
            return None
        placements[label] = page
    return placements if len(set(placements.values())) == 1 else None
