"""Read the fixture's DOM events from its own painted pixels, without DevTools."""

import json

from .pointer_evidence import POINTER_TRACE


# One byte occupies three RGB pixels. A binary channel survives small color
# changes during composition. Keep the strip below the button and near the top
# so bottom clipping, fractional scroll, and pane splits leave it readable.
WIDTH, HEIGHT, TOP = 96, 80, 32


def instrument(page):
    script = f"""<script>
const pointerEvents = {POINTER_TRACE};
const canvas = document.body.appendChild(document.createElement("canvas"));
canvas.style.cssText="position:absolute;pointer-events:none;top:{TOP}px;left:0";
const ctx = canvas.getContext("2d");
const image = ctx.createImageData(canvas.width={WIDTH}, canvas.height={HEIGHT});
""" + """
function paint() {
  const trace=pointerEvents.map(e=>[e.sequence,e.kind,e.point,e.target,e.trusted,e.buttons]);
  const bytes=new TextEncoder().encode(JSON.stringify({
    documentId, clicks, trace, dpr:devicePixelRatio, viewport:[innerWidth,innerHeight],
    userAgent:navigator.userAgent, url:location.href
  }));
  let i=0;
  for (const byte of [197,42,bytes.length,bytes.length>>8,...bytes]) {
    for (let bit=0;bit<9;bit+=3) {
      for (let j=0;j<3;++j)
        image.data[i++]=(byte>>>(bit+j))&1 ? 255 : 0;
      image.data[i++]=255;
    }
  }
  ctx.putImageData(image,0,0);
}
for (const k of ["mousedown","mouseup","pointercancel","mouseout","click","resize"])
  window.addEventListener(k,paint);
paint();
</script>"""
    return page.replace(b"</html>", script.encode("utf-8") + b"</html>")


def decode(rgb):
    """Decode one physical-pixel RGB strip. A missing signature means no first paint yet."""
    def byte(offset):
        start = offset * 9
        return sum((value >= 128) << bit for bit, value in enumerate(rgb[start:start + 8]))

    if (byte(0), byte(1)) != (197, 42):
        return None
    length = byte(2) | (byte(3) << 8)
    if not length or (length + 4) * 9 > len(rgb):
        raise RuntimeError(f"Invalid DOM trace size {length} for {len(rgb)} channels")
    result = json.loads(bytes(byte(i) for i in range(4, 4 + length)))
    fields = ("sequence", "kind", "point", "target", "trusted", "buttons")
    result["pointerEvents"] = [dict(zip(fields, event, strict=True)) for event in result.pop("trace")]
    return result
