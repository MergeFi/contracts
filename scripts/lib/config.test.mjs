import { test, describe } from "node:test";
import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { promisify } from "node:util";

const execFileAsync = promisify(execFile);

/** Reads the shared config in a child process, so the environment is the one under test. */
async function readConfig(env) {
  const { stdout } = await execFileAsync(
    "node",
    [
      "--input-type=module",
      "-e",
      'import("./scripts/lib/config.mjs").then((c) => console.log(JSON.stringify(c)))',
    ],
    { env: { ...process.env, RPC_URL: "", NETWORK_PASSPHRASE: "", NETWORK: "", ...env } },
  );
  return JSON.parse(stdout.trim());
}

describe("scripts/lib/config.mjs", () => {
  test("falls back to testnet defaults", async () => {
    const config = await readConfig({});
    assert.strictEqual(config.RPC_URL, "https://soroban-testnet.stellar.org");
    assert.strictEqual(config.NETWORK_PASSPHRASE, "Test SDF Network ; September 2015");
    assert.strictEqual(config.NETWORK, "testnet");
  });

  test("takes the endpoint, passphrase and network from the environment", async () => {
    const config = await readConfig({
      RPC_URL: "https://rpc.example.test",
      NETWORK_PASSPHRASE: "Example Network ; 2026",
      NETWORK: "futurenet",
    });
    assert.strictEqual(config.RPC_URL, "https://rpc.example.test");
    assert.strictEqual(config.NETWORK_PASSPHRASE, "Example Network ; 2026");
    assert.strictEqual(config.NETWORK, "futurenet");
  });
});
