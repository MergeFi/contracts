import { Networks } from "@stellar/stellar-sdk";

/**
 * The RPC endpoint and network the deploy and invoke scripts talk to. Both read
 * them from here, so a new default only has to change in one place.
 */
export const RPC_URL = process.env.RPC_URL || "https://soroban-testnet.stellar.org";
export const NETWORK_PASSPHRASE = process.env.NETWORK_PASSPHRASE || Networks.TESTNET;
export const NETWORK = process.env.NETWORK || "testnet";
