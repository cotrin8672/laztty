// Executed by Bun with the list of requested packages supplied as JSON.
// Build the dependency graph without evaluating the configuration or the packages.
import { existsSync, realpathSync, statSync } from "node:fs";
import { dirname, join, relative, sep } from "node:path";
import { isBuiltin } from "node:module";

const folder = realpathSync(process.cwd());
const inputs = new Set();
const inModules = path => relative(folder, path).toLowerCase().startsWith("node_modules" + sep);
function track(path) {
  const real = realpathSync(path);
  if (!inModules(real))
    throw new Error("package file outside configuration node_modules: " + real);
  if (statSync(real).size > limits.bytes)
    throw new Error("package file exceeds 1 MiB: " + real);
  inputs.add(real);
  if (inputs.size > limits.files) throw new Error("too many package files");
  return real;
}

// A single entry preserves module identity across all static imports.
const entry = packages.map((id, i) =>
  "import * as p" + i + " from " + JSON.stringify(id) + "; export {p" + i + "};"
).join("\n");
const virtual = join(folder, "__laztty_bun.js");
const result = await Bun.build({
  entrypoints: ["./__laztty_bun.js"],
  target: "browser",
  format: "esm",
  minify: { whitespace: true },
  throw: false,
  plugins: [{
    name: "laztty",
    setup(build) {
      build.onResolve({ filter: /.*/ }, ({ path, kind }) => {
        if (kind.startsWith("entry-point")) return { path: virtual };
        if (isBuiltin(path) || path.startsWith("bun:") || kind === "dynamic-import")
          throw new Error("unsupported runtime import: " + path);
      });
      build.onLoad({ filter: /.*/ }, ({ path }) => {
        if (path === virtual) return { contents: entry, loader: "js" };
        const real = track(path);
        if (!/\.(?:[cm]?[jt]sx?|json)$/i.test(real)) throw new Error("unsupported package file: " + real);
        for (let dir = dirname(real); inModules(dir); dir = dirname(dir)) {
          const manifest = join(dir, "package.json");
          if (existsSync(manifest)) track(manifest);
        }
      });
    },
  }],
});
const error = !result.success ? result.logs.map(e => e.message).join("\n")
  : result.outputs.length !== 1 ? "expected one JavaScript bundle" : null;
console.log(JSON.stringify({ files: [...inputs], error, source: error === null ? await result.outputs[0].text() : "" }));
