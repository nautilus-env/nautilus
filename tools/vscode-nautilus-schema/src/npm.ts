import { execFile } from "child_process";
import { promisify } from "util";

const LSP_PACKAGE = "nautilus-orm-lsp";
const execFileAsync = promisify(execFile);

function npmCommand(tool: "npm" | "npx", args: string[]) {
  return process.platform === "win32"
    ? { command: "cmd.exe", args: ["/d", "/s", "/c", `${tool}.cmd`, ...args] }
    : { command: tool, args };
}

/** Resolve an installed npm server without blocking the extension host or downloading a package. */
export async function resolveNpmLsp(cwd?: string, global = false) {
  const probe = npmCommand("npm", [
    "ls", "--depth=0", "--json", LSP_PACKAGE, ...(global ? ["-g"] : []),
  ]);
  try {
    const { stdout } = await execFileAsync(probe.command, probe.args, {
      cwd,
      encoding: "utf8",
      timeout: 5000,
      windowsHide: true,
    });
    const { dependencies } = JSON.parse(stdout) as { dependencies?: Record<string, unknown> };
    if (dependencies && Object.prototype.hasOwnProperty.call(dependencies, LSP_PACKAGE)) {
      return {
        ...npmCommand("npx", ["--no-install", LSP_PACKAGE]),
        options: { cwd },
      };
    }
  } catch {
    return undefined;
  }
}
