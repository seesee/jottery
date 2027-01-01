/**
 * A real sync server for the tests that need one: started on a free port with a database of its
 * own. E2E_SYNC_SERVER is the binary (`cargo build` in server/, see TESTING.md).
 */
import { spawn, type ChildProcess } from 'node:child_process';
import fs from 'node:fs';
import { createServer } from 'node:net';
import os from 'node:os';
import path from 'node:path';

export const SERVER_BINARY = process.env.E2E_SYNC_SERVER;
/** Of every account on it. Made up */
export const ACCOUNT_PASSWORD = 'An-e2e-Account-1234';

const freePort = () => new Promise<number>(resolve => {
  const probe = createServer().listen(0, '127.0.0.1', () => {
    const { port } = probe.address() as { port: number };
    probe.close(() => resolve(port));
  });
});

export class RealServer {
  private child?: ChildProcess;
  private made = 0;
  private constructor(private readonly dir: string, private readonly port: number, private readonly origin: string) {}

  get endpoint(): string { return `http://localhost:${this.port}`; }

  /** @param origin - Where the app is, which the server has to allow */
  static async start({ sealed, origin }: { sealed: boolean; origin: string }): Promise<RealServer> {
    for (let left = 5; ; left--) {
      const server = new RealServer(fs.mkdtempSync(path.join(os.tmpdir(), 'jottery-e2e-')), await freePort(), origin);
      try {
        await server.run(sealed);
        return server;
      } catch (error) {
        // Another program got the port since it was found free
        if (!server.isPortTaken() || left === 0) throw error;
        await server.stop();
      }
    }
  }

  private isPortTaken = () => fs.readFileSync(path.join(this.dir, 'server.log'), 'utf8').includes('AddrInUse');

  /** As its administrator would: the same accounts, with sealed sync on or off */
  async restart({ sealed }: { sealed: boolean }): Promise<void> {
    await this.end();
    await this.run(sealed);
  }

  private async run(sealed: boolean): Promise<void> {
    const log = fs.openSync(path.join(this.dir, 'server.log'), 'a');
    const child = this.child = spawn(path.resolve(SERVER_BINARY!), [], {
      cwd: this.dir, stdio: ['ignore', log, log], env: {
        PATH: process.env.PATH, DATABASE_URL: `sqlite:${this.dir}/e2e.db?mode=rwc`, PORT: String(this.port), SEALED_SYNC: String(sealed),
        RATE_LIMIT_ENABLED: 'false', CORS_ALLOWED_ORIGINS: this.origin, DEFAULT_ADMIN_PASSWORD: ACCOUNT_PASSWORD, RUST_LOG: 'warn',
      },
    });
    fs.closeSync(log);
    for (let tries = 0; !await fetch(`${this.endpoint}/health`).then(({ ok }) => ok, () => false); tries++) {
      if (tries > 200 || child.exitCode !== null) throw new Error(`The server didn't start: see ${this.dir}/server.log`);
      await new Promise(resolve => setTimeout(resolve, 50));
    }
  }

  private async end(): Promise<void> {
    const child = this.child;
    this.child = undefined;
    if (!child || child.exitCode !== null) return;
    await new Promise<void>(resolve => {
      const kill = setTimeout(() => child.kill('SIGKILL'), 5000);
      child.once('exit', () => { clearTimeout(kill); resolve(); });
      child.kill('SIGTERM');
    });
  }

  async stop(): Promise<void> {
    await this.end();
    fs.rmSync(this.dir, { recursive: true, force: true });
  }

  async call(method: string, route: string, body?: unknown, token?: string): Promise<any> {
    const response = await fetch(this.endpoint + route, {
      method, ...(body !== undefined && { body: JSON.stringify(body) }),
      headers: { 'Content-Type': 'application/json', ...(token && { Authorization: `Bearer ${token}` }) },
    });
    const text = await response.text();
    if (!response.ok) throw new Error(`${method} ${route}: ${response.status} ${text}`);
    return text ? JSON.parse(text) : undefined;
  }

  /** An approved account without a device */
  async account(): Promise<string> {
    const email = `user${++this.made}@example.com`;
    const admin = await this.call('POST', '/api/v1/auth/login', { email: 'admin@localhost', password: ACCOUNT_PASSWORD });
    await this.call('POST', '/api/v1/auth/register-user', { email, password: ACCOUNT_PASSWORD });
    const users = await this.call('GET', '/api/v1/admin/users', undefined, admin.sessionId);
    const { id } = (users.users ?? users).find((user: { email: string }) => user.email === email);
    await this.call('POST', `/api/v1/admin/users/${id}/approve`, {}, admin.sessionId);
    return email;
  }
}
