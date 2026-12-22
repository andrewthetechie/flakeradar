// What the real-server specs share: the CLI that makes the first admin, a
// sign-in, and authenticator codes. `start-mock-install.mjs` exports the
// binary and database the CLI runs against.
import { spawnSync } from "node:child_process";
import { createHmac } from "node:crypto";
import type { BrowserContext } from "@playwright/test";

export const ORIGIN = `http://localhost:${process.env.E2E_CORE_PORT ?? 8543}`;
export const ADMIN = { username: "root", password: "Root-password-1!" };

/** `flakeradar admin create`, with the password on standard input. */
export function createAdmin(): void {
  const result = spawnSync(process.env.E2E_BIN ?? "", ["admin", "create", ADMIN.username], {
    input: `${ADMIN.password}\n`,
    encoding: "utf8",
    env: { ...process.env, FLAKERADAR_DATABASE_URL: process.env.E2E_CLI_DATABASE_URL },
  });
  if (result.status !== 0) throw new Error(`admin create: ${result.stderr}`);
}

/** Signs the context in as the admin, creating them on a fresh install. */
export async function signInAsAdmin(context: BrowserContext): Promise<void> {
  const state = await (await context.request.get(`${ORIGIN}/api/auth/state`)).json();
  if (state.setup_required) createAdmin();
  const reply = await context.request.post(`${ORIGIN}/api/auth/login`, {
    headers: { origin: ORIGIN },
    data: ADMIN,
  });
  if (!reply.ok()) throw new Error(`admin login: ${reply.status()} ${await reply.text()}`);
}

/** The RFC 6238 code an authenticator shows `ahead` steps from now. */
export function totp(base32: string, ahead = 0): string {
  const alphabet = "ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
  const bits = [...base32].map((c) => alphabet.indexOf(c).toString(2).padStart(5, "0")).join("");
  const key = Buffer.from(bits.match(/.{8}/g)!.map((byte) => parseInt(byte, 2)));
  const step = Buffer.alloc(8);
  step.writeBigUInt64BE(BigInt(Math.floor(Date.now() / 30_000) + ahead));
  const mac = createHmac("sha1", key).update(step).digest();
  const at = mac[mac.length - 1] & 0xf;
  return String((mac.readUInt32BE(at) & 0x7fffffff) % 1_000_000).padStart(6, "0");
}
