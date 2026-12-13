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
  const mirror = document.createElement("div");
  const style = getComputedStyle(el);
  for (const prop of ["font", "letterSpacing", "lineHeight", "boxSizing", "padding", "border", "direction", "tabSize", "wordBreak", "overflowWrap", "textAlign"]) {
    mirror.style[prop] = style[prop];
  }
  Object.assign(mirror.style, {
    position: "fixed", visibility: "hidden", pointerEvents: "none",
    left: bounds.left + "px", top: bounds.top + "px", width: bounds.width + "px",
    whiteSpace: el instanceof HTMLTextAreaElement ? style.whiteSpace : "pre"
  });
  const marker = document.createElement("span");
  marker.textContent = "\u200b";
  mirror.append(el.value.substring(0, el.selectionEnd), marker);
  document.body.append(mirror);
  try {
    const r = marker.getBoundingClientRect();
    return px(r.left - el.scrollLeft, r.bottom - el.scrollTop);
  } finally {
    mirror.remove();
  }
})()
