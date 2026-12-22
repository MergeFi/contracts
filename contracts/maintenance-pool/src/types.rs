use soroban_sdk::{contracttype, Address};

/// A recurring maintenance pool tied to a repository or org (identified by
/// an off-chain-assigned `pool_id`, e.g. a hash of "owner/repo"). Sponsors
/// can deposit into it repeatedly (recurring funding, not a single-issue
/// escrow); maintainers draw down rewards for ongoing maintenance work as
/// authorized by the backend oracle.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MaintenancePool {
    pub token: Address,
    /// Address that called `create_pool` (#952). Stored so the backend can
    /// determine pool ownership without relying solely on `PoolCreated` events.
    pub creator: Address,
    /// Current on-chain balance held by the pool. Always equal to
    /// `total_deposited - total_withdrawn`: every `deposit` increases this
    /// and `total_deposited` by the same amount, and every `withdraw` or
    /// `reclaim_deposit` decreases this and increases `total_withdrawn` by
    /// the same amount, so the invariant holds after every call, including
    /// reclaims (#485).
    pub balance: i128,
    /// Running total of every `deposit` ever made into this pool. Never
    /// decreases.
    pub total_deposited: i128,
    /// Running total of every outflow from this pool, from both `withdraw`
    /// (oracle-authorized maintenance draws) and `reclaim_deposit`
    /// (sponsor-initiated refunds after the inactivity window). A reclaim
    /// is tracked here exactly like a withdrawal so `balance` stays in
    /// sync; it does not touch `total_deposited`, since the deposit itself
    /// already happened and is not being undone.
    ///
    /// Running sum of every outflow from this pool, via either `withdraw`
    /// or `reclaim_deposit`. Both are tracked here so `balance ==
    /// total_deposited - total_withdrawn` holds regardless of which path
    /// funds left through.
    pub total_withdrawn: i128,
    pub created_at: u64,
    pub deposit_count: u32,
    /// Timestamp of the most recent `withdraw` call (#42). Used to
    /// determine whether the inactivity window has elapsed for
    /// permissionless deposit reclaim.
    pub last_withdraw_at: u64,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Deposit {
    pub sponsor: Address,
    pub amount: i128,
    /// Set when the deposit sub-record is first created, and **overwritten**
    /// on every subsequent top-up by the same sponsor (see `deposit` in
    /// lib.rs). The original deposit time is not preserved across top-ups.
    /// `reclaim_deposit` folds this into its inactivity-window check (via
    /// `last_pool_activity`), so topping up a deposit also resets that
    /// sponsor's reclaim clock.
    pub timestamp: u64,
}

#[contracttype]
#[derive(Clone, mergefi_common::MergefiKeys)]
pub enum DataKey {
    Admin,
    Oracle,
    Recovery,
    Treasury,
    FeeBps,
    Paused,
    Version,
    Pool(u64),
    // Safety (#958): `Pool(u64)` and `Deposit(u64, u32)` share a u64 pool_id
    // field but Soroban serialises enum variants by their XDR discriminant
    // (an integer tag that is unique per variant) before the payload.
    // `Pool` and `Deposit` have different discriminants, so a key of the form
    // `Pool(0)` and `Deposit(0, 0)` produce distinct byte sequences and can
    // never collide in storage.
    Deposit(u64, u32), // (pool_id, deposit_index)
    /// Running count of pools ever created; incremented by `create_pool` (#947).
    PoolCounter,
    /// Per-call withdraw cap in basis points of pool balance (#815). When set,
    /// a single `withdraw` call cannot exceed `balance * cap_bps / 10_000`.
    WithdrawCapBps,
    /// Whether the pool has been permanently closed via `close_pool` (#953).
    PoolClosed(u64),
}
