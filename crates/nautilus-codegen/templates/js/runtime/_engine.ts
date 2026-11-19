import type { Writable, Readable } from 'stream';
import * as cp   from 'child_process';
import * as fs   from 'fs';
import * as path from 'path';

export interface EnginePoolOptions {
  maxConnections?: number;
  minConnections?: number;
  acquireTimeoutMs?: number;
  idleTimeoutMs?: number | null;
  testBeforeAcquire?: boolean;
  statementCacheCapacity?: number;
  statementTimeoutMs?: number;
  maxConcurrentRequests?: number;
}

const BINARY_NAME        = process.platform === 'win32' ? 'nautilus.exe'        : 'nautilus';
const LEGACY_BINARY_NAME = process.platform === 'win32' ? 'nautilus-engine.exe' : 'nautilus-engine';
const ENGINE_PATH_ENV    = 'NAUTILUS_ENGINE_PATH';
const DEV_ENGINE_ENV     = 'NAUTILUS_DEV_ENGINE';
const STDERR_BUFFER_LIMIT = 64 * 1024;

export class EngineProcess {
  /** @internal */
  declare private proc: cp.ChildProcessWithoutNullStreams | null;
  /** @internal */
  declare private stderrChunks: Buffer[];
  /** @internal */
  declare private stderrSize: number;
  /** @internal */
  declare private enginePath: string | undefined;
  /** @internal */
  declare private migrate: boolean;
  /** @internal */
  declare private poolOptions: EnginePoolOptions;

  constructor(enginePath?: string, migrate = false, poolOptions: EnginePoolOptions = {}) {
    this.enginePath = enginePath;
    this.migrate = migrate;
    this.poolOptions = poolOptions;
    this.proc = null;
    this.stderrChunks = [];
    this.stderrSize = 0;
  }

  spawn(schemaPath: string): void {
    if (this.proc) {
      throw new Error('Engine process is already running');
    }

    this.stderrChunks = [];
    this.stderrSize = 0;
    this._loadDotenv(schemaPath);

    const resolved = this.enginePath ?? this._findEngine(schemaPath);
    const isLegacy = path.basename(resolved).startsWith('nautilus-engine');
    const poolArgs = this._poolArgs();

    const args = isLegacy
      ? ['--schema', schemaPath, ...(this.migrate ? ['--migrate'] : []), ...poolArgs]
      : ['engine', 'serve', '--schema', schemaPath, ...(this.migrate ? ['--migrate'] : []), ...poolArgs];

    this.proc = cp.spawn(resolved, args, {
      stdio: ['pipe', 'pipe', 'pipe'],
    });

    this.proc.stderr.on('data', (chunk: Buffer) => {
      this.stderrChunks.push(chunk);
      this.stderrSize += chunk.length;
      while (this.stderrSize > STDERR_BUFFER_LIMIT && this.stderrChunks.length > 1) {
        this.stderrSize -= this.stderrChunks.shift()!.length;
      }
    });
  }

  /** @internal */
  private _poolArgs(): string[] {
    const args = [];

    if (this.poolOptions.maxConnections != null) {
      args.push('--max-connections', String(this.poolOptions.maxConnections));
    }
    if (this.poolOptions.minConnections != null) {
      args.push('--min-connections', String(this.poolOptions.minConnections));
    }
    if (this.poolOptions.acquireTimeoutMs != null) {
      args.push('--acquire-timeout-ms', String(this.poolOptions.acquireTimeoutMs));
    }

    if (Object.prototype.hasOwnProperty.call(this.poolOptions, 'idleTimeoutMs')) {
      const idleTimeoutMs = this.poolOptions.idleTimeoutMs;
      if (idleTimeoutMs === null) {
        args.push('--disable-idle-timeout');
      } else if (idleTimeoutMs != null) {
        args.push('--idle-timeout-ms', String(idleTimeoutMs));
      }
    }

    if (this.poolOptions.testBeforeAcquire != null) {
      args.push('--test-before-acquire', String(this.poolOptions.testBeforeAcquire));
    }
    if (this.poolOptions.statementCacheCapacity != null) {
      args.push(
        '--statement-cache-capacity',
        String(this.poolOptions.statementCacheCapacity),
      );
    }
    if (this.poolOptions.statementTimeoutMs != null) {
      args.push(
        '--statement-timeout-ms',
        String(this.poolOptions.statementTimeoutMs),
      );
    }
    if (this.poolOptions.maxConcurrentRequests != null) {
      args.push(
        '--max-concurrent-requests',
        String(this.poolOptions.maxConcurrentRequests),
      );
    }

    return args;
  }

  get stdin(): Writable | null {
    return this.proc?.stdin ?? null;
  }

  get stdout(): Readable | null {
    return this.proc?.stdout ?? null;
  }

  isRunning(): boolean {
    return this.proc !== null && this.proc.exitCode === null && !this.proc.killed;
  }

  getStderrOutput(): string {
    return Buffer.concat(this.stderrChunks).toString('utf8');
  }

  async terminate(): Promise<void> {
    const proc = this.proc;
    if (!proc) return;
    this.proc = null;

    return new Promise((resolve) => {
      if (proc.exitCode !== null || proc.killed) {
        resolve();
        return;
      }

      const cleanup = () => { clearTimeout(timer); resolve(); };
      proc.once('exit', cleanup);
      proc.once('error', cleanup);

      try { proc.stdin?.end(); } catch { /* ignore */ }

      const timer = setTimeout(() => {
        try { proc.kill('SIGTERM'); } catch { /* ignore */ }

        const forceTimer = setTimeout(() => {
          try { proc.kill('SIGKILL'); } catch { /* ignore */ }
        }, 5000);
        proc.once('exit', () => clearTimeout(forceTimer));
      }, 100);
    });
  }

  /** @internal */
  private _loadDotenv(schemaPath: string): void {
    const dirs = [];
    const seen = new Set();

    let dir = path.resolve(path.dirname(schemaPath));
    while (true) {
      if (!seen.has(dir)) { dirs.push(dir); seen.add(dir); }
      const parent = path.dirname(dir);
      if (parent === dir) break;
      dir = parent;
    }

    const cwd = process.cwd();
    if (!seen.has(cwd)) dirs.push(cwd);

    for (const d of dirs) {
      const envPath = path.join(d, '.env');
      if (!fs.existsSync(envPath)) continue;

      let content;
      try { content = fs.readFileSync(envPath, 'utf8'); } catch { continue; }

      for (const line of content.split('\n')) {
        const trimmed = line.trim();
        if (!trimmed || trimmed.startsWith('#')) continue;
        const eqIdx = trimmed.indexOf('=');
        if (eqIdx < 1) continue;

        const key   = trimmed.slice(0, eqIdx).trim();
        let   value = trimmed.slice(eqIdx + 1).trim();

        if (
          value.length >= 2 &&
          ((value[0] === '"'  && value[value.length - 1] === '"') ||
           (value[0] === "'"  && value[value.length - 1] === "'"))
        ) {
          value = value.slice(1, -1);
        }

        if (key && !(key in process.env)) {
          process.env[key] = value;
        }
      }

      break;
    }
  }

  /**
   * Find the engine binary: `NAUTILUS_ENGINE_PATH`, then `PATH`.
   *
   * Local `target/{debug,release}` builds are only considered with
   * `NAUTILUS_DEV_ENGINE=1`: searching the schema's ancestors by default
   * would run any `nautilus` binary a parent directory happens to hold.
   *
   * @internal
   */
  private _findEngine(schemaPath: string): string {
    const explicit = process.env[ENGINE_PATH_ENV];
    if (explicit) return explicit;

    for (const name of [BINARY_NAME, LEGACY_BINARY_NAME]) {
      const found = this._which(name);
      if (found) return found;
    }

    if (process.env[DEV_ENGINE_ENV] === '1') {
      const local = this._findWorkspaceBinary(schemaPath);
      if (local) return local;
    }

    throw new Error(
      `nautilus binary not found.\n` +
      `Install it with: npm install @y0gm4/nautilus-orm\n` +
      `or set ${ENGINE_PATH_ENV} to the binary's path.`,
    );
  }

  /** @internal */
  private _findWorkspaceBinary(schemaPath: string): string | null {
    for (const root of this._searchRoots(schemaPath)) {
      for (const buildDir of ['debug', 'release']) {
        for (const name of [BINARY_NAME, LEGACY_BINARY_NAME]) {
          const candidate = path.join(root, 'target', buildDir, name);
          try {
            fs.accessSync(candidate, fs.constants.X_OK);
            return candidate;
          } catch { /* keep searching */ }
        }
      }
    }
    return null;
  }

  /** @internal */
  private _searchRoots(schemaPath?: string): string[] {
    const roots = [];
    const seen = new Set();

    if (schemaPath) {
      let dir = path.resolve(path.dirname(schemaPath));
      while (true) {
        if (!seen.has(dir)) {
          roots.push(dir);
          seen.add(dir);
        }
        const parent = path.dirname(dir);
        if (parent === dir) break;
        dir = parent;
      }
    }

    const cwd = process.cwd();
    if (!seen.has(cwd)) {
      roots.push(cwd);
    }

    return roots;
  }

  /** @internal */
  private _which(name: string): string | null {
    // On Windows, delegate to `where.exe` so that the system PATH (not the
    // bash-mangled PATH exposed by Git Bash) is searched correctly.
    if (process.platform === 'win32') {
      try {
        const result = cp.spawnSync('where.exe', [name], { encoding: 'utf8' });
        if (result.status === 0 && result.stdout) {
          const first = result.stdout.trim().split(/\r?\n/)[0];
          if (first) return first;
        }
      } catch { /* where.exe not available — fall through to manual search */ }
    }

    const envPath = process.env['PATH'] ?? '';
    const sep     = process.platform === 'win32' ? ';' : ':';
    for (const dir of envPath.split(sep)) {
      if (!dir) continue;
      const candidate = path.join(dir, name);
      try {
        fs.accessSync(candidate, fs.constants.X_OK);
        return candidate;
      } catch { /* not found or not executable */ }
    }
    return null;
  }
}
