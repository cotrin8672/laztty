# /// script
# requires-python = ">=3.11"
# dependencies = ["pillow>=11.2", "psutil>=6", "websocket-client>=1.8"]
# ///
"""Record and verify nested pane close and backdrop switching in two private windows."""

import argparse
import ctypes as ct
import itertools
import json
import threading
from ctypes import wintypes as wt
from pathlib import Path
from tempfile import TemporaryDirectory

import check_pane_cards_windows as cards
from check_distribution_desktop import RUNTIME, loaded_runtime, sha256
from distribution_desktop.window import (
    PrivateWindow,
    WindowEnum,
    api,
    attach_thread,
    check,
    current_thread,
    enum_desktop,
    input_desktop_name,
    map_key,
    owner,
    peek,
    post,
    set_thread_desktop,
    set_thread_dpi,
    user32,
    window_class,
)
from PIL import Image, ImageChops, ImageDraw, ImageFont

get_window = api(user32, "GetWindow", wt.HWND, wt.HWND, wt.UINT)
dialog_item = api(user32, "GetDlgItem", wt.HWND, wt.HWND, ct.c_int)
keys = ct.c_ubyte * 256
get_keys = api(user32, "GetKeyboardState", wt.BOOL, ct.POINTER(ct.c_ubyte))
set_keys = api(user32, "SetKeyboardState", wt.BOOL, ct.POINTER(ct.c_ubyte))

NAMES = (
    "nested",
    "transparent",
    "click-right",
    "click-lower",
    "acrylic",
    "click-upper",
    "close",
)
TITLES = (
    "3つのペイン",
    "背景を切り替え",
    "右ペインをクリック",
    "左下ペインをクリック",
    "背景を戻す",
    "左上ペインを選択",
    "左上を閉じる・右ペインは固定",
)
KEYS = (
    "F9 / F10",
    "Ctrl+Shift+B",
    "Click",
    "Click",
    "Ctrl+Shift+B",
    "Click",
    "F11 / Yes",
)


def backdrop(w):
    value = ct.c_int()
    cards.require(
        cards.get_dwm_attribute(w.hwnd, 38, ct.byref(value), ct.sizeof(value)) == 0,
        "Unable to read native backdrop",
    )
    return value.value


def toggle(w):
    """Run the actual chord against only the attached private thread's input queue."""
    errors = []
    original = backdrop(w)

    def send():
        try:
            check(set_thread_desktop(w.desktop))
            peek(ct.byref(wt.MSG()), None, 0, 0, 0)
            caller = current_thread()
            check(attach_thread(caller, w.thread_id, True))
            old = keys()
            try:
                check(get_keys(old))
                state = keys(*old)
                for key in (0x10, 0x11, 0xA0, 0xA2):
                    state[key] |= 0x80
                check(set_keys(state))
                for key in (0x11, 0x10, ord("B")):
                    check(post(w.hwnd, 0x100, key, 1 | map_key(key, 0) << 16))
                check(
                    post(
                        w.hwnd,
                        0x101,
                        ord("B"),
                        1 | map_key(ord("B"), 0) << 16 | 3 << 30,
                    )
                )
                w.until(
                    lambda: backdrop(w) != original,
                    "Ctrl+Shift+B changed native DWM attribute",
                    3,
                )
            finally:
                check(set_keys(old))
                for key in (0x10, 0x11):
                    check(post(w.hwnd, 0x101, key, 1 | map_key(key, 0) << 16 | 3 << 30))
                check(attach_thread(caller, w.thread_id, False))
        except (OSError, RuntimeError, TimeoutError) as exc:
            errors.append(exc)

    worker = threading.Thread(target=send, daemon=True)
    worker.start()
    worker.join(5)
    cards.require(not worker.is_alive(), "Private key chord timed out")
    if errors:
        raise errors[0]


def confirm_button(w, button_id):
    buttons = []

    @WindowEnum
    def visit(hwnd, _):
        pid = wt.DWORD()
        owner(hwnd, ct.byref(pid))
        name = ct.create_unicode_buffer(64)
        window_class(hwnd, name, len(name))
        if (
            pid.value == w.pid
            and name.value == "#32770"
            and get_window(hwnd, 4) == w.hwnd
        ):
            buttons.append(dialog_item(hwnd, button_id))
        return True

    check(enum_desktop(w.desktop, visit, 0))
    return buttons[0] if len(buttons) == 1 else None


def confirmation(w, button_id):
    cards.post_key(w, 0x7A)
    button = w.until(
        lambda: confirm_button(w, button_id), "owned close confirmation button"
    )
    return lambda: (
        check(post(button, 0x201, 1, 6 | 6 << 16)),
        check(post(button, 0x202, 0, 6 | 6 << 16)),
    )


def plate_scans(frame, left, right, cell):
    cw, ch = cell
    y = left[1] + (cards.ROWS - 3) * ch
    x = left[0] + 29 * cw
    xright = right[0] + 29 * cw
    # The Windows non-client border can occupy the first physical pixel on deactivation.
    gap = frame.getpixel((4, 4))
    return [
        cards.scan(frame, y, 0, gap, contrast=1),
        cards.scan(frame, x, 1, gap, contrast=1),
        cards.scan(frame, xright, 1, gap, contrast=1),
    ]


def sample(w, action=None):
    return cards.capture(w, 0.52, action)


def pty_history(case):
    return [
        [json.loads(line) for line in (case / f"pty-{pane}").read_text().splitlines()]
        for pane in range(3)
    ]


def orange_signal(image, right_edge):
    # The retiring PTY alone uses an orange background. The color difference remains
    # measurable as it fades and its clipping rectangle changes.
    red, _, blue = image.crop((0, 0, right_edge, image.height)).split()
    return ImageChops.subtract(red, blue).getextrema()[1]


def record(exe, output, transparent_close):
    output.mkdir(parents=True)
    binaries = {
        name: {"path": str(exe.parent / name), "sha256": sha256(exe.parent / name)}
        for name in RUNTIME
    }
    report = {
        "exe": str(exe),
        "binaries": binaries,
        "close_mode": "transparent" if transparent_close else "acrylic",
    }
    with TemporaryDirectory(prefix="laztty-close-") as directory:
        case = Path(directory)
        report["profile"] = cards.configure(
            case,
            None,
            key_bindings="""
laztty.keymap.set('n', '<F11>', laztty.action.close_current_pane({confirm=true}))
laztty.keymap.set('n', '<C-S-b>', laztty.action.toggle_backdrop())
""",
        )
        check(set_thread_dpi(ct.c_void_p(-4)))
        desk = input_desktop_name()
        w = PrivateWindow(exe, case, output / "process.log", 0)
        try:
            w.until(lambda: cards.settled(w, 0), "startup")
            w.focus_terminal()
            w.message(0x0086, 1)
            w.message(0x0007)
            sample(w, lambda: cards.post_key(w, 0x78))
            left = w.until(lambda: cards.settled(w, 1), "left split")
            box = cards.marker(left, 1)
            cw, ch = (box[2] - box[0]) // 2, box[3] - box[1]
            cards.select_pane(w, 1, left, (cw, ch))
            sample(w, lambda: cards.post_key(w, 0x79))
            nested = w.until(lambda: cards.settled(w, 2), "nested split")
            orig = [cards.marker(nested, i) for i in range(3)]
            targets = [(m[0] + 6 * cw, m[1] + 3 * ch) for m in orig]
            frames, stable = [sample(w)], [nested]
            report.update(
                cell_px=[cw, ch],
                dpi=w.dpi(),
                runtime=loaded_runtime(w.pid, binaries),
                hwnd=w.hwnd,
            )
            report["nested_glyphs"] = [cards.glyph(nested, m, cw, ch) for m in orig]
            report["nested_pty"] = pty_history(case)
            report["stages"] = {}

            def stage(name, action):
                frames.append(sample(w, action))
                stable.append(w.capture())
                image = stable[-1]
                report["stages"][name] = {
                    "dwm": backdrop(w),
                    "pty_history": pty_history(case),
                    "markers": [cards.marker(image, i) for i in range(3)],
                    "plates": plate_scans(image, orig[1], orig[0], (cw, ch)),
                    "focus": cards.active_markers(image),
                    "glyphs": [
                        cards.glyph(image, m, cw, ch) if m else None
                        for m in [cards.marker(image, i) for i in range(3)]
                    ],
                }

            stage("transparent", lambda: toggle(w))
            stage("click-right", lambda: w.click(targets[0]))
            stage("click-lower", lambda: w.click(targets[2]))
            stage("acrylic", lambda: toggle(w))
            stage("click-upper", lambda: w.click(targets[1]))
            if transparent_close:
                toggle(w)
                sample(w)
            # Cancel once before accepting; this must keep all three panes and the same active PTY.
            confirmation(w, 7)()
            w.until(lambda: not confirm_button(w, 7), "dismissed No dialog")
            cards.require(
                all(cards.marker(w.capture(), i) for i in range(3)),
                "Cancel removed a pane",
            )
            accept = confirmation(w, 6)
            before = w.capture()
            frames.append([(0, before), *sample(w, accept)])
            final = w.until(
                lambda: (
                    im
                    if cards.marker(im := w.capture(), 1) is None
                    and cards.marker(im, 2)
                    else None
                ),
                "removed upper-left pane",
            )
            stable.append(final)
            report.update(
                before_markers=orig,
                after_markers=[cards.marker(final, i) for i in range(3)],
                nested_plates=plate_scans(nested, orig[1], orig[0], (cw, ch)),
                close_samples=[
                    {
                        "ms": ms,
                        "retiring_orange": orange_signal(im, orig[0][0] - cw),
                        "markers": [cards.marker(im, i) for i in range(3)],
                        "plates": plate_scans(im, orig[1], orig[0], (cw, ch)),
                    }
                    for ms, im in frames[-1]
                ],
            )
            for name, pane in [
                ("click-right", 0),
                ("click-lower", 2),
                ("click-upper", 1),
            ]:
                cards.require(
                    report["stages"][name]["focus"] == [pane],
                    f"hit-test failed at {name}",
                )
            for pane, target in [(0, targets[0]), (2, targets[1])]:
                w.click(target)
                w.until(
                    lambda pane=pane: cards.active_markers(w.capture()) == [pane],
                    f"after close click to pane {pane}",
                )
            report["post_close_hit_panes"] = [0, 2]
            report["close_pty"] = pty_history(case)
            report["cancel_preserved"] = True
            report["private_desktop_unchanged"] = desk == input_desktop_name()
            cards.require(report["private_desktop_unchanged"], "Input desktop switched")
        finally:
            w.close()
    for name, seq, image in zip(NAMES, frames, stable):
        path = output / name
        path.mkdir()
        image.save(output / (name + ".png"))
        for ms, im in seq:
            im.save(path / f"{ms:04}.png", compress_level=1)
    (output / "result.json").write_text(json.dumps(report, indent=2), encoding="utf-8")
    return report


def validate(r):
    start = r["before_markers"]
    end = r["after_markers"]
    cards.require(
        r["stages"]["transparent"]["dwm"] != 3 and r["stages"]["acrylic"]["dwm"] == 3,
        "native backdrop state",
    )
    cards.require(
        [history[-1] for history in r["nested_pty"]] == cards.final_grids(),
        "unexpected nested PTY grid",
    )
    cards.require(
        [r["close_pty"][i][-1] for i in (0, 2)]
        == [cards.final_grids()[0], [cards.final_grids()[2][0], cards.ROWS]],
        "wrong surviving PTY sizes",
    )
    for stage in r["stages"].values():
        cards.require(
            stage["pty_history"] == r["nested_pty"], "backdrop or focus resized a PTY"
        )
        cards.require(stage["markers"] == start, "toggle moved a terminal")
        cards.require(
            stage["glyphs"] == r["nested_glyphs"], "toggle changed glyph ink bounds"
        )
        cards.require(
            stage["plates"] == r["nested_plates"], "toggle changed pane-card geometry"
        )
    cards.require(
        [len(s) for s in r["nested_plates"]] == [2, 2, 1],
        "nested cards or gutters missing",
    )
    cards.require(
        end[0] == start[0] and end[1] is None and end[2] == start[1],
        "wrong close endpoint",
    )
    signal = [frame["retiring_orange"] for frame in r["close_samples"]]
    fade_steps = {v for v in signal if signal[-1] + 5 < v < signal[0] - 5}
    cards.require(
        len(fade_steps) >= 2 and signal[-1] < 5,
        f"retiring content did not fade out: {signal}",
    )
    ys = []
    together = set()
    initial_card_top = r["nested_plates"][1][1][0]
    final_card_top = r["nested_plates"][1][0][0]
    initial_offset = start[2][1] - initial_card_top
    for s in r["close_samples"]:
        fixed, _, moving = s["markers"]
        cards.require(fixed == start[0], "close shifted stationary right sibling")
        cards.require(
            s["plates"][2] == r["nested_plates"][2],
            "close shifted independent right card bounds",
        )
        left_cards = s["plates"][1]
        if moving and len(left_cards) == 2:
            card_top = left_cards[-1][0]
            if final_card_top < card_top < initial_card_top:
                cards.require(
                    abs((moving[1] - card_top) - initial_offset) <= r["cell_px"][1],
                    "text and visible survivor card separated",
                )
                together.add(card_top)
        if moving and (not ys or moving[1] != ys[-1]):
            ys.append(moving[1])
    cards.require(
        len([y for y in ys if start[1][1] < y < start[2][1]]) >= 2,
        f"close snapped: {ys}",
    )
    cards.require(
        len(together) >= 2,
        f"surviving card and text need multiple shared intermediate positions: {together}",
    )
    cards.require(
        all(b < a for a, b in itertools.pairwise(ys)), f"wrong direction on close: {ys}"
    )


def archive(directory, phases=NAMES):
    frames = [
        [
            (int(path.stem), Image.open(path).convert("RGB"))
            for path in sorted((directory / n).glob("*.png"))
        ]
        for n in phases
    ]
    stable = [Image.open(directory / (n + ".png")).convert("RGB") for n in phases]
    return frames, stable


def close_still(before, after):
    def samples(directory):
        return json.loads((directory / "acrylic" / "result.json").read_text())[
            "close_samples"
        ]

    current = samples(after)
    moving = [s for s in current if s["markers"][2] is not None]
    midpoint = (moving[0]["markers"][2][1] + moving[-1]["markers"][2][1]) / 2
    intermediate = min(moving, key=lambda s: abs(s["markers"][2][1] - midpoint))
    prior = max(
        (s for s in samples(before) if s["ms"] <= intermediate["ms"]),
        key=lambda s: s["ms"],
    )
    images = [
        Image.open(directory / "acrylic" / "close" / f"{sample['ms']:04}.png").convert(
            "RGB"
        )
        for directory, sample in [(before, prior), (after, intermediate)]
    ]
    width, height = images[0].size
    canvas = Image.new("RGB", (width * 2 + 48, height + 95), "#172332")
    draw = ImageDraw.Draw(canvas)
    face = ImageFont.truetype("YuGothB.ttc", 22)
    draw.text(
        (16, 8), "左上を閉じる　同じ時点の実ウィンドウ", font=face, fill="#eff6ff"
    )
    for i, (label, sample, image) in enumerate(
        zip(("変更前", "変更後"), (prior, intermediate), images)
    ):
        x = 16 + i * (width + 16)
        draw.text(
            (x, 48), f"{label}　採取 +{sample['ms']} ms", font=face, fill="#c4d3e6"
        )
        canvas.paste(image, (x, 80))
    canvas.save(after / "close-comparison.png")


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("exe", type=Path)
    p.add_argument("output", type=Path)
    p.add_argument("--before", type=Path)
    p.add_argument("--baseline", action="store_true")
    args = p.parse_args()
    args.output.mkdir(parents=True, exist_ok=False)
    for mode in ("acrylic", "transparent"):
        folder = args.output / mode
        report = record(args.exe.resolve(), folder, mode == "transparent")
        if not args.baseline:
            validate(json.loads((folder / "result.json").read_text()))
    if args.before:
        close_still(args.before, args.output)
        batch = []
        for label, folder in [("変更前", args.before), ("変更後", args.output)]:
            frames, stills = archive(folder / "acrylic")
            transparent, transparent_stills = archive(
                folder / "transparent", ("close",)
            )
            frames.append(transparent[-1])
            stills.append(transparent_stills[-1])
            batch.append((label, frames, stills))
        video = cards.encode(
            batch,
            args.output,
            report["profile"]["font"],
            titles=(*TITLES, "透明背景で左上を閉じる・右ペインは固定"),
            keys=(*KEYS, "F11 / Yes"),
            still_phase=1,
            video_name="pane-close-toggle.mp4",
            still_name="backdrop-comparison.png",
        )

        (args.output / "video.json").write_text(
            json.dumps(video, indent=2), encoding="utf-8"
        )


if __name__ == "__main__":
    main()
