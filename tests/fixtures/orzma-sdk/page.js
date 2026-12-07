import { isOrzmaAvailable, orzma } from "./orzma-web.js";

const bridge = isOrzmaAvailable();
const events = [];
const keys = [];
const trusted = [];

function normalize(value) {
  return value instanceof Uint8Array ? { bytes: Array.from(value) } : value;
}

async function rpc(method, payload) {
  try {
    return { ok: true, value: normalize(await orzma.call(method, payload)) };
  } catch (error) {
    return { ok: false, error: error.message };
  }
}

const record = (value) => events.push(normalize(value));
if (bridge) {
  orzma.on("from-app", record);
}
document.addEventListener("keydown", (event) => {
  keys.push(event.key);
  trusted.push(event.isTrusted);
});

window.sdkFixture = {
  state: () => ({
    bridge,
    document: performance.timeOrigin,
    preload: window.sdkPreload ?? null,
    title: document.title,
    text: document.querySelector("input").value,
    keys,
    trusted,
    events,
  }),
  rpc,
  rpcBytes: () => rpc("echo", Uint8Array.of(0, 1, 254, 255)),
  emit: (payload) => orzma.emit("from-page", payload),
  emitBytes: () => orzma.emit("from-page", Uint8Array.of(0, 1, 254, 255)),
  unsubscribe: () => orzma.off("from-app", record),
  frameScope() {
    return new Promise((resolve) => {
      const frame = document.createElement("iframe");
      frame.hidden = true;
      frame.src = "./frame.html";
      frame.onload = () => {
        resolve({
          bridge: typeof frame.contentWindow.orzma === "object",
          preload: frame.contentWindow.sdkPreload ?? null,
          title: frame.contentDocument?.title,
        });
      };
      document.body.append(frame);
    });
  },
  keyboardFrame(leafUrl) {
    const outer = document.createElement("iframe");
    outer.title = "Outer keyboard frame";
    Object.assign(outer.style, {
      position: "absolute",
      left: "12px",
      top: "38px",
      width: "200px",
      height: "100px",
      border: "0",
    });
    let childState = null;
    window.addEventListener("message", (event) => {
      if (event.source === outer.contentWindow?.frames[0] &&
          event.data?.fixture === "sdk-keyboard-frame") {
        childState = event.data;
      }
    });
    window.sdkFixture.keyboardState = () => {
      const nested = outer.contentDocument?.querySelector("iframe");
      if (!childState || !nested) return null;
      const outerRect = outer.getBoundingClientRect();
      const nestedRect = nested.getBoundingClientRect();
      return {
        ...childState,
        outer: {
          origin: outer.contentWindow.location.origin,
          bridge: typeof outer.contentWindow.orzma !== "undefined",
          preload: outer.contentWindow.sdkPreload ?? null,
        },
        topOrigin: location.origin,
        dpr: devicePixelRatio,
        click: [
          outerRect.left + nestedRect.left + childState.center[0],
          outerRect.top + nestedRect.top + childState.center[1],
        ],
      };
    };
    window.sdkFixture.renavigateKeyboardLeaf = (destination) => {
      const nested = outer.contentDocument.querySelector("iframe");
      const url = new URL(destination ?? nested.src);
      if (!destination) url.searchParams.set("visit", "2");
      childState = null;
      nested.src = url;
      return url.href;
    };
    window.sdkFixture.sampleKeyboardLeaf = () => {
      outer.contentDocument.querySelector("iframe").contentWindow.postMessage("sdk-keyboard-snapshot", "*");
    };
    const frameUrl = new URL("./keyboard-frame.html", location.href);
    if (leafUrl) frameUrl.searchParams.set("leaf", leafUrl);
    outer.src = frameUrl;
    document.body.append(outer);
  },
  async assets() {
    const [binary, json] = await Promise.all([fetch("./payload.bin"), fetch("./payload.json")]);
    if (!binary.ok || !json.ok) throw new Error("fixture asset load failed");
    return {
      binary: Array.from(new Uint8Array(await binary.arrayBuffer())),
      json: await json.json(),
    };
  },
};
