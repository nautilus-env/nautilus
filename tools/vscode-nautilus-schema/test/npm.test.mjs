import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { mkdir, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { promisify } from "node:util";
import { transform } from "esbuild";

const source = await readFile(new URL("../src/npm.ts", import.meta.url), "utf8");
const { code } = await transform(source, { loader: "ts", format: "esm" });
const { resolveNpmLsp } = await import(`data:text/javascript,${encodeURIComponent(code)}`);

test("finds and runs an installed npm LSP from the workspace", async (t) => {
  const cwd = await mkdtemp(join(tmpdir(), "nautilus npm "));
  t.after(() => rm(cwd, { recursive: true, force: true }));
  const dependency = "nautilus-orm-lsp";
  const modules = join(cwd, "node_modules");
  const packageDir = join(modules, dependency);
  const binDir = join(modules, ".bin");
  const bin = "nautilus-orm-lsp";
  await mkdir(packageDir, { recursive: true });
  await mkdir(binDir);
  await writeFile(join(cwd, "package.json"), JSON.stringify({
    name: "fixture", version: "1.0.0", dependencies: { [dependency]: "1.0.0" },
  }));
  await writeFile(join(packageDir, "package.json"), JSON.stringify({
    name: dependency, version: "1.0.0", bin: { [bin]: "cli.js" },
  }));
  await writeFile(join(packageDir, "cli.js"), "console.log('LSP fixture')\n");
  if (process.platform === "win32") {
    await writeFile(join(binDir, `${bin}.cmd`), `@node "%~dp0..\\${dependency}\\cli.js"\r\n`);
  } else {
    await writeFile(join(binDir, bin), "#!/usr/bin/env node\nconsole.log('LSP fixture')\n", { mode: 0o755 });
  }

  const lookup = resolveNpmLsp(cwd);
  assert.ok(lookup instanceof Promise);
  const server = await lookup;
  assert.ok(server);
  const { stdout } = await promisify(execFile)(server.command, server.args, {
    ...server.options, timeout: 5000, windowsHide: true,
  });
  assert.equal(stdout.trim(), "LSP fixture");
});

test("ignores a workspace with no installed npm LSP", async (t) => {
  const cwd = await mkdtemp(join(tmpdir(), "nautilus npm missing "));
  t.after(() => rm(cwd, { recursive: true, force: true }));
  await writeFile(join(cwd, "package.json"), '{"name":"fixture","version":"1.0.0"}');
  assert.equal(await resolveNpmLsp(cwd), undefined);
});
