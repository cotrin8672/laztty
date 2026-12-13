// Return physical viewport pixels only. Never send input values out of the page.
(() => {
  const el = document.activeElement;
  const px = (x, y) => [Math.round(x * devicePixelRatio), Math.round(y * devicePixelRatio)];
  if (!el) return null;
  if (el.isContentEditable) {
    const selection = getSelection();
    if (!selection?.rangeCount) return null;
    const range = selection.getRangeAt(0).cloneRange();
    range.collapse(false);
    const r = range.getBoundingClientRect();
    return px(r.left, r.bottom);
  }
  if (!(el instanceof HTMLTextAreaElement || el instanceof HTMLInputElement)) return null;
  const bounds = el.getBoundingClientRect();
  if (el.selectionEnd === null || el.type === "password") return px(bounds.left, bounds.bottom);
  // A mirror in the document would fire the application's MutationObserver
  // and could change its layout. Measure text without attaching any nodes.
  const context = new OffscreenCanvas(1, 1).getContext("2d");
  if (!context) return px(bounds.left, bounds.bottom);
  const style = getComputedStyle(el);
  context.font = style.font || style.fontSize + " " + style.fontFamily;
  context.letterSpacing = style.letterSpacing;
  context.direction = style.direction;
  const left = parseFloat(style.paddingLeft);
  const width = Math.max(1, el.clientWidth - left - parseFloat(style.paddingRight));
  const height = parseFloat(style.lineHeight) || parseFloat(style.fontSize) * 1.2;
  const lines = el.value.slice(0, el.selectionEnd).split("\n");
  const wrap = el instanceof HTMLTextAreaElement && el.wrap !== "off";
  let row = lines.length, x = 0;
  for (const line of lines) {
    x = context.measureText(line).width;
    if (wrap && x > width) {
      const extra = Math.ceil(x / width) - 1;
      row += extra;
      x -= extra * width;
    }
  }
  if (style.direction === "rtl") x = width - x;
  const y = el instanceof HTMLInputElement ? (el.clientHeight + height) / 2
      : parseFloat(style.paddingTop) + row * height;
  return px(bounds.left + el.clientLeft + left + x - el.scrollLeft,
            bounds.top + el.clientTop + y - el.scrollTop);
})()
