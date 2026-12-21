//! MergeFi Recurring Maintenance Pool Contract
//!
//! Unlike the escrow contract (funds tied to a single issue) or the
//! milestones contract (a lump sum allocated across issues in a release),
//! a maintenance pool is a standing balance tied to a repository or org.
//! Sponsors can deposit into it repeatedly over time; maintainers draw
//! down rewards for ongoing maintenance-type work as authorized by the
//! backend oracle, which tracks off-chain maintenance activity.
#![no_std]
#![warn(missing_docs)]

mod error;
mod events;
mod types;

#[cfg(test)]
mod test;

use error::Error;
use events::*;
use soroban_sdk::{contract, contractimpl, token, Address, BytesN, Env, Vec};
use types::{DataKey, Deposit, MaintenancePool};

use mergefi_common::{extend_instance_ttl, BPS_DENOMINATOR};

/// Inactivity window (in seconds) after which a deposit becomes
/// permissionlessly reclaimable by its original sponsor (#42). If no
/// `withdraw` occurs against the pool for this duration, any sponsor
/// can reclaim their own deposit. This mirrors escrow's GRACE_PERIOD
/// concept but applied per-deposit rather than per-pool.
///
/// Set to 90 days rather than escrow's 14-day `GRACE_PERIOD`: escrow and
/// milestones fund a single issue or release toward one fixed deadline, so
/// a short grace period after that deadline is enough to tell a stalled
/// payout from a healthy one. A maintenance pool has no deadline at all —
/// it funds ongoing upkeep of a repo/org, and maintenance activity is
/// naturally sporadic (a quiet month between releases is normal, not a
/// sign the admin has disappeared). A 14-day window would let a sponsor
/// reclaim funds during an ordinary lull; 90 days gives enough margin to
/// tell "the pool is between maintenance cycles" from "the admin is gone".
pub const INACTIVITY_WINDOW: u64 = 90 * 24 * 60 * 60; // 90 days

/// Maximum number of deposits a single pool may record (issue #94).
/// `deposit` and `withdraw` refresh the TTL of every deposit sub-record in
/// a loop over `deposit_count`, so an unbounded count would make those
/// calls grow without limit, and Soroban caps a transaction footprint at
/// 100 ledger entries (a cap of 100 would already exceed it). Mirrors
/// `MAX_SPONSORS` in escrow/milestones.
///
/// Set higher than escrow/milestones' `MAX_SPONSORS` (20): those contracts
/// are scoped to one issue or release, typically funded by a small,
/// one-off set of sponsors. A maintenance pool is scoped to an entire
/// repo/org and stays open indefinitely, so it accumulates sponsors over
/// a much longer lifetime. 50 deposit entries plus the parent `Pool`
/// record still sit comfortably under the 100-entry footprint ceiling
/// that rules out 100 itself.
pub const MAX_DEPOSITS: u32 = 50;

/// Current version of the storage schema. Incremented on breaking layout changes.
const CONTRACT_VERSION: u32 = 2;

// The `#[contract]` and `#[contractimpl]` macros generate additional items
// (instance storage fields, spec functions, client methods, arg helpers)
// that rustdoc sees but that aren't annotated here. Suppress the lint at the
// module level for that macro-generated surface, then re-enable it on the
// hand-written `#[contractimpl]` block below so every entrypoint is still
// checked.
#[allow(missing_docs)]
mod contract {
    use super::*;

    #[contract]
    pub struct MaintenancePoolContract;

    #[contractimpl]
    impl MaintenancePoolContract {
        /// One-time setup. Requires `admin`'s own authorization, so nobody can
        /// name a third-party address as admin without that address's consent
        /// — see `docs/access-control-audit.md` for what this does and does
        /// not protect against (it does not stop initializer front-running).
        pub fn initialize(
            env: Env,
            admin: Address,
            oracle: Address,
            treasury: Address,
            fee_bps: u32,
            recovery: Option<Address>,
        ) -> Result<(), Error> {
            admin.require_auth();
            oracle.require_auth();

            if env.storage().instance().has(&DataKey::Admin) {
                return Err(Error::AlreadyInitialized);
            }
            if fee_bps > mergefi_common::MAX_FEE_BPS {
                return Err(Error::InvalidFee);
            }
            if fee_bps as i128 > BPS_DENOMINATOR {
                return Err(Error::InvalidFee);
            }
            mergefi_common::reject_self_address(&env, &treasury)
                .map_err(|_| Error::InvalidTreasury)?;
            env.storage().instance().set(&DataKey::Admin, &admin);
            env.storage().instance().set(&DataKey::Oracle, &oracle);
            env.storage().instance().set(&DataKey::Treasury, &treasury);
            env.storage().instance().set(&DataKey::FeeBps, &fee_bps);
            env.storage()
                .instance()
                .set(&DataKey::Version, &CONTRACT_VERSION);
            env.storage().instance().set(&DataKey::Paused, &false);
            if let Some(r) = recovery.clone() {
                env.storage().instance().set(&DataKey::Recovery, &r);
            }
            extend_instance_ttl(&env);
            ContractInitialized {
                admin,
                oracle,
                treasury,
                fee_bps,
                recovery,
            }
            .publish(&env);
            Ok(())
        }

        /// Explicitly create the pool for `pool_id` before accepting deposits.
        ///
        /// A pool must be created with an explicit `create_pool` call before
        /// it can receive deposits. This prevents a typo'd `pool_id` from
        /// silently funding a brand-new pool instead of the intended one (#812).
        /// Requires creator authorization.
        pub fn create_pool(
            env: Env,
            pool_id: u64,
            creator: Address,
            token: Address,
        ) -> Result<(), Error> {
            if is_paused(&env) {
                return Err(Error::ContractPaused);
            }

            creator.require_auth();

            let pkey = DataKey::Pool(pool_id);
            if env.storage().persistent().has(&pkey) {
                return Err(Error::PoolAlreadyExists);
            }

            let pool = MaintenancePool {
                token: token.clone(),
                creator: creator.clone(),
                balance: 0,
                total_deposited: 0,
                total_withdrawn: 0,
                created_at: env.ledger().timestamp(),
                deposit_count: 0,
                last_withdraw_at: 0,
            };
            env.storage().persistent().set(&pkey, &pool);
            extend_ttl(&env, &pkey);

            // Increment the pool counter so get_pool_count stays accurate (#947).
            let count: u64 = env
                .storage()
                .instance()
                .get(&DataKey::PoolCounter)
                .unwrap_or(0u64);
            env.storage()
                .instance()
                .set(&DataKey::PoolCounter, &(count + 1));

            extend_instance_ttl(&env);
            PoolCreated {
                pool_id,
                sponsor: creator.clone(),
                token,
                created_at: pool.created_at,
                creator,
            }
            .publish(&env);
            Ok(())
        }

        /// Sponsor deposits `amount` of `token` into an existing pool identified by
        /// `pool_id`. The pool must have been created via `create_pool` first;
        /// depositing into an unknown pool_id returns `PoolNotFound` (#812).
        /// Subsequent deposits must use the same token as the pool was created with.
        /// Requires sponsor authorization. Every deposit is recorded so the
        /// full contribution history can be queried.
        pub fn deposit(
            env: Env,
            pool_id: u64,
            sponsor: Address,
            token: Address,
            amount: i128,
        ) -> Result<(), Error> {
            if is_paused(&env) {
                return Err(Error::ContractPaused);
            }
            if is_pool_closed(&env, pool_id) {
                return Err(Error::PoolClosed);
            }

            sponsor.require_auth();

            if amount <= 0 {
                return Err(Error::InvalidAmount);
            }

            let pkey = DataKey::Pool(pool_id);
            let is_new_pool = !env.storage().persistent().has(&pkey);
            let mut pool: MaintenancePool = match env.storage().persistent().get(&pkey) {
                Some(p) => p,
                None => MaintenancePool {
                    token: token.clone(),
                    creator: sponsor.clone(),
                    balance: 0,
                    total_deposited: 0,
                    total_withdrawn: 0,
                    created_at: env.ledger().timestamp(),
                    deposit_count: 0,
                    last_withdraw_at: 0,
                },
            };
            let mut pool: MaintenancePool = env
                .storage()
                .persistent()
                .get(&pkey)
                .ok_or(Error::PoolNotFound)?;

            if pool.deposit_count > 0 && pool.token != token {
                return Err(Error::TokenMismatch);
            }

            let mut existing_index = None;
            let search_limit = pool.deposit_count.min(MAX_DEPOSITS);
            for i in 0..search_limit {
                let dkey = DataKey::Deposit(pool_id, i);
                if let Some(deposit) = env.storage().persistent().get::<_, Deposit>(&dkey) {
                    if deposit.sponsor == sponsor {
                        existing_index = Some(i);
                        break;
                    }
                }
            }

            if existing_index.is_none() && pool.deposit_count >= MAX_DEPOSITS {
                return Err(Error::TooManyDeposits);
            }

            // `measure_transfer_delta` snapshots this *contract's total* balance
            // of `token` before and after the transfer, not a balance scoped to
            // `pool_id` — the contract has no such per-pool token balance to
            // read, since all pools sharing a token draw from the same
            // underlying account. This is safe from a concurrent-deposit
            // interleaving a different pool's transfer into this delta only
            // because Soroban executes one contract invocation to completion
            // before starting the next against the same contract instance
            // (issue #960): there is no concurrent/interleaved execution
            // *within* a single contract's storage to race against here, so
            // the before/after balance reads below always bracket exactly this
            // call's own transfer.
            let token_client = token::Client::new(&env, &token);
            let actual_received = mergefi_common::measure_transfer_delta(
                &env,
                &token,
                &env.current_contract_address(),
                || {
                    token_client.transfer(&sponsor, env.current_contract_address(), &amount);
                },
            );

            if actual_received < 0 {
                return Err(Error::DeflationaryTransfer);
            }
            if actual_received == 0 {
                return Err(Error::InvalidAmount);
            }

            pool.balance = pool
                .balance
                .checked_add(actual_received)
                .ok_or(Error::ArithmeticOverflow)?;
            pool.total_deposited = pool
                .total_deposited
                .checked_add(actual_received)
                .ok_or(Error::ArithmeticOverflow)?;

            if let Some(index) = existing_index {
                let dkey = DataKey::Deposit(pool_id, index);
                let mut deposit: Deposit = env
                    .storage()
                    .persistent()
                    .get(&dkey)
                    .ok_or(Error::DepositNotFound)?;
                deposit.amount = deposit
                    .amount
                    .checked_add(actual_received)
                    .ok_or(Error::ArithmeticOverflow)?;
                deposit.timestamp = env.ledger().timestamp();
                env.storage().persistent().set(&dkey, &deposit);
                extend_ttl(&env, &dkey);
            } else {
                let index = pool.deposit_count;
                pool.deposit_count = pool
                    .deposit_count
                    .checked_add(1)
                    .ok_or(Error::DepositCountOverflow)?;

                let dkey = DataKey::Deposit(pool_id, index);
                env.storage().persistent().set(
                    &dkey,
                    &Deposit {
                        sponsor: sponsor.clone(),
                        amount: actual_received,
                        timestamp: env.ledger().timestamp(),
                    },
                );
                extend_ttl(&env, &dkey);
            }

            env.storage().persistent().set(&pkey, &pool);
            extend_ttl(&env, &pkey);

            // Refresh every prior deposit sub-record so older entries don't
            // archive while the pool stays active with recurring new deposits.
            // The newly-written record at `index` was already extended above;
            // the loop covers the full range so all historical records are refreshed.
            for i in 0..pool.deposit_count {
                extend_ttl(&env, &DataKey::Deposit(pool_id, i));
            }
            extend_instance_ttl(&env);
            if is_new_pool {
                PoolCreated {
                    pool_id,
                    sponsor: sponsor.clone(),
                    token: token.clone(),
                    created_at: pool.created_at,
                    creator: sponsor.clone(),
                }
                .publish(&env);
            }
            PoolDeposited {
                pool_id,
                sponsor,
                token,
                amount: actual_received,
                balance: pool.balance,
            }
            .publish(&env);

            Ok(())
        }

        /// Oracle-authorized: pays `amount` out of the pool, split across
        /// `recipients` (basis-points weights summing to 10 000) after
        /// deducting the protocol fee via `mergefi_common::compute_split`
        /// — the same path escrow and milestones use (#483, #484).
        /// Rejects if the pool balance is insufficient.
        pub fn withdraw(
            env: Env,
            pool_id: u64,
            recipients: Vec<(Address, u32)>,
            amount: i128,
        ) -> Result<(), Error> {
            if is_paused(&env) {
                return Err(Error::ContractPaused);
            }

            require_oracle(&env)?.require_auth();

            if amount <= 0 {
                return Err(Error::InvalidAmount);
            }

            let pkey = DataKey::Pool(pool_id);
            let mut pool: MaintenancePool = env
                .storage()
                .persistent()
                .get(&pkey)
                .ok_or(Error::PoolNotFound)?;

            if amount > pool.balance {
                return Err(Error::InsufficientBalance);
            }

            // Per-call withdraw cap: a single call cannot withdraw more than
            // `cap_bps / 10_000` of the current pool balance (#815). Guards
            // against a compromised oracle draining the pool in one transaction.
            if let Some(cap_bps) = env
                .storage()
                .instance()
                .get::<_, u32>(&DataKey::WithdrawCapBps)
            {
                let cap_amount = pool
                    .balance
                    .checked_mul(cap_bps as i128)
                    .ok_or(Error::ArithmeticOverflow)?
                    / BPS_DENOMINATOR;
                if amount > cap_amount {
                    return Err(Error::WithdrawCapExceeded);
                }
            }

            let fee_bps: u32 =
                mergefi_common::get_fee_bps::<DataKey>(&env).ok_or(Error::NotInitialized)?;
            let treasury: Address =
                mergefi_common::require_treasury::<DataKey>(&env).ok_or(Error::NotInitialized)?;
            let payouts =
                mergefi_common::compute_split(&env, amount, fee_bps, &recipients, &treasury)
                    .map_err(|e| match e {
                        mergefi_common::SplitError::EmptyRecipients
                        | mergefi_common::SplitError::ZeroWeight
                        | mergefi_common::SplitError::DuplicateRecipient
                        | mergefi_common::SplitError::WeightMismatch
                        | mergefi_common::SplitError::InvalidSplit => Error::InvalidSplit,
                        mergefi_common::SplitError::SelfPayout => Error::SelfPayout,
                        mergefi_common::SplitError::TooManyRecipients => Error::TooManyRecipients,
                        mergefi_common::SplitError::Overflow => Error::ArithmeticOverflow,
                    })?;

            let token_client = token::Client::new(&env, &pool.token);
            let contract_address = env.current_contract_address();

            pool.balance = pool
                .balance
                .checked_sub(amount)
                .ok_or(Error::ArithmeticOverflow)?;
            pool.total_withdrawn = pool
                .total_withdrawn
                .checked_add(amount)
                .ok_or(Error::ArithmeticOverflow)?;
            pool.last_withdraw_at = env.ledger().timestamp();
            env.storage().persistent().set(&pkey, &pool);
            extend_ttl(&env, &pkey);

            if payouts.fee > 0 {
                token_client.transfer(&contract_address, &treasury, &payouts.fee);
                PoolPaidTo {
                    pool_id,
                    recipient: treasury.clone(),
                    amount: payouts.fee,
                }
                .publish(&env);
            }
            for (recipient, share) in payouts.shares.iter() {
                if share > 0 {
                    token_client.transfer(&contract_address, &recipient, &share);
                    PoolPaidTo {
                        pool_id,
                        recipient,
                        amount: share,
                    }
                    .publish(&env);
                } else {
                    PoolRecipientSkipped {
                        pool_id,
                        recipient,
                        total_amount: amount,
                    }
                    .publish(&env);
                }
            }

            // Refresh all deposit sub-records on every withdrawal so historical
            // deposit records stay queryable across a long-running pool's lifetime.
            for i in 0..pool.deposit_count {
                extend_ttl(&env, &DataKey::Deposit(pool_id, i));
            }
            extend_instance_ttl(&env);
            PoolWithdrawn {
                pool_id,
                amount,
                fee: payouts.fee,
                treasury,
            }
            .publish(&env);

            Ok(())
        }

        /// Permissionless deposit reclaim after the pool's inactivity window
        /// has elapsed (#42). If no `withdraw` has occurred against the pool
        /// for `INACTIVITY_WINDOW` seconds, any original sponsor can reclaim
        /// their own deposit — providing a non-admin-gated recovery path for
        /// sponsors whose pool admin has gone permanently unresponsive.
        ///
        /// The inactivity window resets every time `withdraw` is called, so
        /// an actively-managed pool is never affected. Only the original
        /// deposit sponsor can reclaim their own deposit; funds always return
        /// to the address on record, never to an arbitrary caller.
        ///
        /// Rejects if:
        /// - The pool doesn't exist
        /// - The deposit index is out of range
        /// - The caller is not the deposit's original sponsor
        /// - The inactivity window hasn't elapsed since the last withdrawal
        /// - The pro-rata share of the current pool balance rounds to zero
        ///
        /// Intentionally **not blocked** while paused, as it is a
        /// sponsor-protective operation that moves funds back toward refund
        /// paths (see docs/pause-circuit-breaker-design.md principle 1).
        pub fn reclaim_deposit(
            env: Env,
            pool_id: u64,
            deposit_index: u32,
            sponsor: Address,
        ) -> Result<(), Error> {
            sponsor.require_auth();

            let pkey = DataKey::Pool(pool_id);
            let mut pool: MaintenancePool = env
                .storage()
                .persistent()
                .get(&pkey)
                .ok_or(Error::PoolNotFound)?;

            let dkey = DataKey::Deposit(pool_id, deposit_index);
            let deposit: Deposit = env
                .storage()
                .persistent()
                .get(&dkey)
                .ok_or(Error::DepositNotFound)?;

            if deposit.sponsor != sponsor {
                return Err(Error::NotDepositSponsor);
            }

            let now = env.ledger().timestamp();
            let last_activity = last_pool_activity(&pool, &deposit);
            if now < last_activity.saturating_add(INACTIVITY_WINDOW) {
                return Err(Error::InactivityWindowNotElapsed);
            }

            // Reject a second reclaim before any other check so we never
            // transfer from a zeroed record (#479).
            if deposit.amount == 0 {
                return Err(Error::AlreadyReclaimed);
            }

            let mut total_unreclaimed = 0i128;
            for index in 0..pool.deposit_count {
                let outstanding: Deposit = env
                    .storage()
                    .persistent()
                    .get(&DataKey::Deposit(pool_id, index))
                    .ok_or(Error::DepositNotFound)?;
                total_unreclaimed = total_unreclaimed
                    .checked_add(outstanding.amount)
                    .ok_or(Error::ArithmeticOverflow)?;
            }

            // If this sponsor holds the only remaining (non-zero) deposit, give
            // them the entire pool balance rather than the rounded-down pro-rata
            // share. This prevents integer division from locking a dust remainder
            // in the contract permanently (#814).
            let is_sole_remaining = {
                let mut nonzero_count = 0u32;
                for index in 0..pool.deposit_count {
                    let d: Deposit = env
                        .storage()
                        .persistent()
                        .get(&DataKey::Deposit(pool_id, index))
                        .ok_or(Error::DepositNotFound)?;
                    if d.amount > 0 {
                        nonzero_count += 1;
                    }
                }
                nonzero_count == 1
            };
            let transfer_amount = if is_sole_remaining {
                pool.balance
            } else {
                pool.balance
                    .checked_mul(deposit.amount)
                    .ok_or(Error::ArithmeticOverflow)?
                    / total_unreclaimed
            };
            if transfer_amount == 0 {
                return Err(Error::InsufficientBalance);
            }

            // Zero the deposit record **before** the transfer so a re-entrant or
            // repeated call cannot drain other sponsors' funds (#479).
            let mut zeroed = deposit.clone();
            zeroed.amount = 0;
            env.storage().persistent().set(&dkey, &zeroed);

            let token_client = token::Client::new(&env, &pool.token);
            token_client.transfer(&env.current_contract_address(), &sponsor, &transfer_amount);

            pool.balance = pool
                .balance
                .checked_sub(transfer_amount)
                .ok_or(Error::ArithmeticOverflow)?;
            // A reclaim is a capital outflow and must be tracked the same way as a
            // normal withdrawal, so that get_pool and any off-chain accounting that
            // reads total_withdrawn always reflects the full amount that left the
            // pool. Without this update, reclaimed funds appear as "still in" the
            // pool, breaking balance invariants. (#485)
            pool.total_withdrawn = pool
                .total_withdrawn
                .checked_add(transfer_amount)
                .ok_or(Error::ArithmeticOverflow)?;
            env.storage().persistent().set(&pkey, &pool);
            extend_ttl(&env, &pkey);
            extend_instance_ttl(&env);
            DepositReclaimed {
                pool_id,
                sponsor,
                deposit_index,
                amount: transfer_amount,
            }
            .publish(&env);

            Ok(())
        }

        /// Permissionless TTL refresh: re-extends `pool_id`'s persistent-storage
        /// TTL (and those of all its `Deposit` sub-records) by the standard flat
        /// bump, without touching any pool state. Exists because individual
        /// deposit entries have their own TTL and will archive independently of
        /// the parent `MaintenancePool` record if never re-extended.
        ///
        /// This matters most for the maintenance pool because it is explicitly
        /// designed to be open-ended and long-lived ("it never finishes") — the
        /// contract with the longest expected lifetime also has the largest
        /// accumulation of historical deposit records, each of which needs its
        /// own TTL refreshed to stay queryable. Without periodic `keep_alive`
        /// calls, `get_deposit` silently breaks for older records even while the
        /// pool itself remains fully active.
        ///
        /// Unlike `escrow::keep_alive`, pools have no deadline timestamp, so
        /// this applies the flat ~29-day bump rather than a deadline-scaled
        /// extension. Call it at least once within any ~29-day window to keep
        /// the full deposit history alive and enumerable.
        ///
        /// Callable by anyone and needs no authorization: it can only ever keep
        /// records alive longer, never change what they hold.
        ///
        /// Intentionally **not blocked** while paused, as it only refreshes TTLs
        /// and never moves funds or changes pool state (see
        /// docs/pause-circuit-breaker-design.md principle 1). See also the
        /// `pause` doc comment for the full list of pause-exempt operations.
        pub fn keep_alive(env: Env, pool_id: u64) -> Result<(), Error> {
            let pkey = DataKey::Pool(pool_id);
            let pool: MaintenancePool = env
                .storage()
                .persistent()
                .get(&pkey)
                .ok_or(Error::PoolNotFound)?;

            extend_ttl(&env, &pkey);

            // Keep every deposit sub-record alive alongside the parent so the
            // full contribution history advertised by the README stays queryable.
            for i in 0..pool.deposit_count {
                extend_ttl(&env, &DataKey::Deposit(pool_id, i));
            }

            PoolKeptAlive { pool_id }.publish(&env);
            Ok(())
        }

        /// Admin-only function to sweep excess token balances above what is owed
        /// to pool obligations (issue #39). This recovers stray transfers or
        /// direct token sends that aren't accounted for by any pool record.
        ///
        /// The sweep amount is computed as `actual_token_balance - pool.balance`.
        /// This ensures a sweep can never drain funds that are legitimately owed
        /// to sponsors or withdrawable as rewards; it can only recover the true
        /// surplus.
        ///
        /// Requires admin authorization.
        ///
        /// # Arguments
        /// * `pool_id` - The pool identifier to sweep for.
        /// * `token` - The token contract to query balance from.
        /// * `recipient` - Address to send swept tokens to (typically treasury, but
        ///   admin-controlled for flexibility).
        ///
        /// Intentionally **not blocked** while paused, as it is an admin
        /// recovery operation that drains stranded funds (see
        /// docs/pause-circuit-breaker-design.md principle 1).
        pub fn sweep(
            env: Env,
            pool_id: u64,
            token: Address,
            recipient: Address,
        ) -> Result<i128, Error> {
            require_admin(&env)?.require_auth();

            let pkey = DataKey::Pool(pool_id);
            let pool: MaintenancePool = env
                .storage()
                .persistent()
                .get(&pkey)
                .ok_or(Error::PoolNotFound)?;

            // Sweeping surplus back to the contract itself is a no-op at best and
            // an accounting error at worst; reject it the same way initialize
            // rejects treasury == contract (issue #329).
            mergefi_common::reject_self_address(&env, &recipient)
                .map_err(|_| Error::InvalidTreasury)?;

            // Verify the token matches the pool's token to avoid sweeping from
            // wrong pools or accidental token address mistakes.
            if pool.token != token {
                return Err(Error::TokenMismatch);
            }

            // Query actual balance from the token contract.
            let token_client = token::Client::new(&env, &token);
            let contract_address = env.current_contract_address();
            let actual_balance = token_client.balance(&contract_address);

            // Compute the true surplus: anything beyond what the pool tracks as owed.
            let surplus = actual_balance.saturating_sub(pool.balance);

            // If there's a surplus, transfer it to the recipient and emit the event.
            if surplus > 0 {
                token_client.transfer(&contract_address, &recipient, &surplus);
                PoolSwept {
                    pool_id,
                    recipient,
                    token,
                    amount: surplus,
                }
                .publish(&env);
            }
            Ok(surplus)
        }

        /// Pause the contract. Blocked calls: `deposit`, `withdraw`.
        /// Still available while paused: `reclaim_deposit`, `sweep`,
        /// `keep_alive`, all `get_*` views, `unpause`, `set_admin`,
        /// `set_oracle`, `set_treasury`, `recover_admin`, `migrate`, `upgrade`.
        /// This list can drift from the actual gating; each pause-exempt
        /// function's own doc comment is the source of truth and explains why
        /// it is exempt.
        pub fn pause(env: Env) -> Result<(), Error> {
            let admin = require_admin(&env)?;
            admin.require_auth();

            env.storage().instance().set(&DataKey::Paused, &true);
            extend_instance_ttl(&env);
            ContractPaused { admin }.publish(&env);
            Ok(())
        }

        /// Unpause the contract, restoring normal operation.
        pub fn unpause(env: Env) -> Result<(), Error> {
            let admin = require_admin(&env)?;
            admin.require_auth();

            env.storage().instance().set(&DataKey::Paused, &false);
            extend_instance_ttl(&env);
            ContractUnpaused { admin }.publish(&env);
            Ok(())
        }

        /// Returns whether the contract is currently paused.
        pub fn is_paused_view(env: Env) -> bool {
            is_paused(&env)
        }

        /// Permanently close a maintenance pool. Admin-only.
        ///
        /// A closed pool:
        /// - Rejects new `deposit` calls with `Error::PoolClosed`.
        /// - Rejects new `withdraw` calls (oracle draws) with `Error::PoolClosed`.
        /// - Still allows `reclaim_deposit` so sponsors can recover their funds
        ///   after the inactivity window.
        ///
        /// Closing is permanent — there is no `reopen_pool` function. If the
        /// pool needs to be active again, create a new one. Emits `PoolClosedEvent`.
        pub fn close_pool(env: Env, pool_id: u64) -> Result<(), Error> {
            let admin = require_admin(&env)?;
            admin.require_auth();

            // Verify the pool exists.
            if !env.storage().persistent().has(&DataKey::Pool(pool_id)) {
                return Err(Error::PoolNotFound);
            }

            if is_pool_closed(&env, pool_id) {
                return Err(Error::PoolAlreadyClosed);
            }

            env.storage()
                .persistent()
                .set(&DataKey::PoolClosed(pool_id), &true);

            extend_instance_ttl(&env);
            PoolClosedEvent { pool_id, admin }.publish(&env);
            Ok(())
        }

        /// Returns whether the pool has been permanently closed via `close_pool`.
        pub fn is_pool_closed_view(env: Env, pool_id: u64) -> bool {
            is_pool_closed(&env, pool_id)
        }

        /// Upgrade the contract's wasm code. Requires admin authorization.
        /// Does not advance the stored version; call `migrate` after this.
        /// See docs/upgrade-storage-migration-design.md.
        pub fn upgrade(env: Env, new_wasm_hash: BytesN<32>) -> Result<(), Error> {
            let admin = require_admin(&env)?;
            admin.require_auth();

            env.deployer()
                .update_current_contract_wasm(new_wasm_hash.clone());
            extend_instance_ttl(&env);

            let current_version = env
                .storage()
                .instance()
                .get::<_, u32>(&DataKey::Version)
                .unwrap_or(0);

            ContractUpgraded {
                admin,
                wasm_hash: new_wasm_hash,
                version: current_version,
            }
            .publish(&env);
            Ok(())
        }

        /// Apply storage migrations through this code version. Call after
        /// `upgrade`; an already-migrated contract accepts a retry.
        ///
        /// `from_version = 0` is explicitly rejected: a contract that predates the
        /// Version key must not silently report v2 without actually migrating its
        /// storage layout. If a v0 contract needs upgrading, initialize a fresh
        /// instance or implement the actual v0→v2 data migration here.
        pub fn migrate(env: Env, from_version: u32) -> Result<(), Error> {
            require_admin(&env)?.require_auth();

            let current_version = env
                .storage()
                .instance()
                .get::<_, u32>(&DataKey::Version)
                .unwrap_or(0);
            if current_version == CONTRACT_VERSION {
                extend_instance_ttl(&env);
                return Ok(());
            }

            // Reject from_version = 0: a contract with Admin but no Version key
            // would appear to be v0, and calling migrate(0) would write Version = 2
            // without performing any actual storage migration, leaving the contract
            // in an inconsistent state (reports v2, contains v0 data).
            if from_version == 0 {
                return Err(Error::InvalidVersion);
            }

            if current_version != from_version || from_version >= CONTRACT_VERSION {
                return Err(Error::InvalidVersion);
            }

            env.storage()
                .instance()
                .set(&DataKey::Version, &CONTRACT_VERSION);
            extend_instance_ttl(&env);
            Ok(())
        }

        /// Returns the maintenance pool record for `pool_id`.
        pub fn get_pool(env: Env, pool_id: u64) -> Result<MaintenancePool, Error> {
            env.storage()
                .persistent()
                .get(&DataKey::Pool(pool_id))
                .ok_or(Error::PoolNotFound)
        }

        /// Returns `true` when a pool with `pool_id` exists, `false` otherwise (#947).
        ///
        /// A cheaper alternative to `get_pool` for callers that only need an
        /// existence check without loading the full pool record.
        pub fn pool_exists(env: Env, pool_id: u64) -> bool {
            env.storage()
                .persistent()
                .has(&DataKey::Pool(pool_id))
        }

        /// Returns the total number of pools ever created by `create_pool` (#947).
        ///
        /// The count is maintained in instance storage and incremented by every
        /// successful `create_pool` call.  Because pools are never destroyed,
        /// the value is monotonically increasing and equals the number of live pools.
        pub fn get_pool_count(env: Env) -> u64 {
            env.storage()
                .instance()
                .get(&DataKey::PoolCounter)
                .unwrap_or(0u64)
        /// Returns the address that created `pool_id` (#952).
        ///
        /// This is the `creator` argument passed to `create_pool`, now
        /// persisted in `MaintenancePool.creator` so the backend can
        /// verify ownership without relying solely on `PoolCreated` event
        /// indexing.  Panics with `PoolNotFound` when no pool exists for
        /// `pool_id`.
        pub fn get_pool_creator(env: Env, pool_id: u64) -> Result<Address, Error> {
            let pool: MaintenancePool = env
                .storage()
                .persistent()
                .get(&DataKey::Pool(pool_id))
                .ok_or(Error::PoolNotFound)?;
            Ok(pool.creator)
        }

        /// Returns the `index`-th deposit recorded for `pool_id`.
        pub fn get_deposit(env: Env, pool_id: u64, index: u32) -> Result<Deposit, Error> {
            if !env.storage().persistent().has(&DataKey::Pool(pool_id)) {
                return Err(Error::PoolNotFound);
            }
            env.storage()
                .persistent()
                .get(&DataKey::Deposit(pool_id, index))
                .ok_or(Error::DepositNotFound)
        }

        /// Returns the slot index of `sponsor`'s existing deposit in `pool_id`,
        /// or `None` if the sponsor has no deposit (#820).
        ///
        /// Clients use this to answer two questions in one read:
        /// - Is this sponsor already in the pool? (existing sponsors can always
        ///   top up even at capacity.)
        /// - Would a *new* deposit be rejected with `TooManyDeposits`?
        ///   (`None` + `pool.deposit_count >= MAX_DEPOSITS` → yes)
        pub fn get_deposit_index(
            env: Env,
            pool_id: u64,
            sponsor: Address,
        ) -> Result<Option<u32>, Error> {
            let pool: MaintenancePool = env
                .storage()
                .persistent()
                .get(&DataKey::Pool(pool_id))
                .ok_or(Error::PoolNotFound)?;
            for i in 0..pool.deposit_count {
                if let Some(deposit) = env
                    .storage()
                    .persistent()
                    .get::<_, Deposit>(&DataKey::Deposit(pool_id, i))
                {
                    if deposit.sponsor == sponsor {
                        return Ok(Some(i));
                    }
                }
            }
            Ok(None)
        }

        /// Returns the admin address stored in instance storage.
        pub fn get_admin(env: Env) -> Result<Address, Error> {
            env.storage()
                .instance()
                .get(&DataKey::Admin)
                .ok_or(Error::NotInitialized)
        }

        /// Returns the treasury address stored in instance storage.
        pub fn get_treasury(env: Env) -> Result<Address, Error> {
            mergefi_common::require_treasury::<DataKey>(&env).ok_or(Error::NotInitialized)
        }

        /// Returns the oracle address stored in instance storage.
        pub fn get_oracle(env: Env) -> Result<Address, Error> {
            env.storage()
                .instance()
                .get(&DataKey::Oracle)
                .ok_or(Error::NotInitialized)
        }

        /// Returns the fee basis points stored in instance storage.
        pub fn get_fee_bps(env: Env) -> Result<u32, Error> {
            mergefi_common::get_fee_bps::<DataKey>(&env).ok_or(Error::NotInitialized)
        }

        /// Returns the current contract version.
        pub fn get_version(env: Env) -> u32 {
            env.storage().instance().get(&DataKey::Version).unwrap_or(0)
        }

        /// Returns the basis-point denominator used for fees and payouts.
        pub fn get_bps_denominator(_env: Env) -> i128 {
            BPS_DENOMINATOR
        }

        /// Returns the maximum number of deposits recorded per pool.
        pub fn get_max_deposits(_env: Env) -> u32 {
            MAX_DEPOSITS
        }

        /// Returns the deposit inactivity window in seconds.
        pub fn get_inactivity_window(_env: Env) -> u64 {
            INACTIVITY_WINDOW
        }

        /// Admin-only: rotate the admin address. Requires both current admin
        /// and new admin authorization.
        pub fn set_admin(env: Env, new_admin: Address) -> Result<(), Error> {
            let old_admin = require_admin(&env)?;
            old_admin.require_auth();
            new_admin.require_auth();
            env.storage().instance().set(&DataKey::Admin, &new_admin);
            extend_instance_ttl(&env);
            AdminChanged {
                old_admin,
                new_admin,
            }
            .publish(&env);
            Ok(())
        }

        /// Admin-only: rotate the oracle address. Requires current admin,
        /// current oracle, and new oracle authorization (#962) — mirroring
        /// the two-party requirement `set_admin` already applies, so a
        /// compromised admin alone cannot silently swap the oracle to a
        /// colluding address.
        pub fn set_oracle(env: Env, new_oracle: Address) -> Result<(), Error> {
            // Authorization first — matches escrow::set_oracle ordering (#799).
            require_admin(&env)?.require_auth();
            new_oracle.require_auth();
            let old_oracle = require_oracle(&env)?;
            old_oracle.require_auth();
            env.storage().instance().set(&DataKey::Oracle, &new_oracle);
            extend_instance_ttl(&env);
            OracleChanged {
                old_oracle,
                new_oracle,
            }
            .publish(&env);
            Ok(())
        }

        /// Recovery-authorized admin rotation: if a recovery address was provided at
        /// initialize, that address may appoint a new admin. This covers the
        /// "admin key permanently lost" scenario.
        pub fn recover_admin(env: Env, new_admin: Address) -> Result<(), Error> {
            let recovery: Address = env
                .storage()
                .instance()
                .get(&DataKey::Recovery)
                .ok_or(Error::NotInitialized)?;
            recovery.require_auth();
            new_admin.require_auth();
            env.storage().instance().set(&DataKey::Admin, &new_admin);
            extend_instance_ttl(&env);
            AdminRecovered {
                recovery,
                new_admin,
            }
            .publish(&env);
            Ok(())
        }

        /// Admin-only: rotate the treasury address.
        pub fn set_treasury(env: Env, new_treasury: Address) -> Result<(), Error> {
            require_admin(&env)?.require_auth();
            if new_treasury == env.current_contract_address() {
                return Err(Error::InvalidTreasury);
            }
            let old_treasury =
                mergefi_common::require_treasury::<DataKey>(&env).ok_or(Error::NotInitialized)?;
            mergefi_common::reject_self_address(&env, &new_treasury)
                .map_err(|_| Error::InvalidTreasury)?;
            env.storage()
                .instance()
                .set(&DataKey::Treasury, &new_treasury);
            extend_instance_ttl(&env);
            TreasuryChanged {
                old_treasury,
                new_treasury,
            }
            .publish(&env);
            Ok(())
        }

        /// Admin-only: update the protocol fee basis points (#808). The fee
        /// controls what fraction of every `withdraw` amount is redirected to
        /// the treasury. Requires admin authorization. The new fee must not
        /// exceed `BPS_DENOMINATOR` (10 000 bps = 100 %).
        pub fn set_fee_bps(env: Env, new_fee_bps: u32) -> Result<(), Error> {
            let admin = require_admin(&env)?;
            admin.require_auth();

            let old_fee_bps: u32 =
                mergefi_common::get_fee_bps::<DataKey>(&env).ok_or(Error::NotInitialized)?;

            mergefi_common::validate_fee_change(old_fee_bps, new_fee_bps)
                .map_err(|_| Error::InvalidFee)?;

            env.storage().instance().set(&DataKey::FeeBps, &new_fee_bps);
            extend_instance_ttl(&env);
            FeeBpsChanged {
                admin,
                old_fee_bps,
                new_fee_bps,
            }
            .publish(&env);
            Ok(())
        }

        /// Returns the creation timestamp of `pool_id` (#816). The timestamp is
        /// recorded once when the pool is first created by `deposit` and never
        /// changes thereafter. It is part of the `get_pool` return value but is
        /// surfaced here as a cheap standalone accessor.
        pub fn get_pool_created_at(env: Env, pool_id: u64) -> Result<u64, Error> {
            let pool: MaintenancePool = env
                .storage()
                .persistent()
                .get(&DataKey::Pool(pool_id))
                .ok_or(Error::PoolNotFound)?;
            Ok(pool.created_at)
        }

        /// Admin-only: set or clear the per-call withdraw cap (#815).
        ///
        /// `cap_bps` is a basis-point fraction of the pool's current balance.
        /// For example, `2500` means a single `withdraw` call cannot exceed
        /// 25% of the pool balance. Pass `None` to remove the cap entirely.
        /// Rejects values above `BPS_DENOMINATOR` (10 000 = 100%).
        pub fn set_withdraw_cap(env: Env, cap_bps: Option<u32>) -> Result<(), Error> {
            require_admin(&env)?.require_auth();
            match cap_bps {
                Some(bps) => {
                    if bps as i128 > BPS_DENOMINATOR {
                        return Err(Error::InvalidFee);
                    }
                    env.storage().instance().set(&DataKey::WithdrawCapBps, &bps);
                }
                None => {
                    env.storage().instance().remove(&DataKey::WithdrawCapBps);
                }
            }
            extend_instance_ttl(&env);
            Ok(())
        }

        /// Returns the current per-call withdraw cap in basis points, or `None`
        /// if no cap is configured.
        pub fn get_withdraw_cap(env: Env) -> Option<u32> {
            env.storage().instance().get(&DataKey::WithdrawCapBps)
        }
    }
} // mod contract

// Explicit re-exports (#1027): the crate root exposes only the contract type
// and the client/args helpers `#[contractimpl]` generates for it. Event
// structs are an indexer concern, so they live under `events` rather than
// being glob-exported alongside the contract API.
pub use contract::{
    MaintenancePoolContract, MaintenancePoolContractArgs, MaintenancePoolContractClient,
};

/// Event types published by the maintenance-pool contract.
///
/// These mirror the on-chain event schema and are intended for indexers and
/// off-chain consumers that decode contract events; they are not needed to
/// call the contract.
pub mod events {
    pub use crate::contract::{
        AdminChanged, AdminRecovered, ContractInitialized, ContractPaused, ContractUnpaused,
        ContractUpgraded, DepositReclaimed, FeeBpsChanged, OracleChanged, PoolCreated,
        PoolDeposited, PoolKeptAlive, PoolPaidTo, PoolRecipientSkipped, PoolSwept, PoolWithdrawn,
        TreasuryChanged,
    };
}

/// Computes the most recent activity timestamp for a pool, considering all
/// activity signals that should reset the inactivity window for deposit reclaim.
///
/// Returns the latest of:
/// - `pool.last_withdraw_at`: The most recent `withdraw` call. This is the
///   primary activity signal — an actively managed pool that regularly pays
///   out maintenance rewards should never become reclaimable.
/// - `pool.created_at`: The pool creation timestamp. This prevents a brand-new
///   pool with no withdrawals yet from immediately becoming reclaimable.
/// - `deposit.timestamp`: The timestamp of the specific deposit being evaluated
///   for reclaim. This prevents a new or recently topped-up deposit from
///   becoming immediately reclaimable even if the pool itself has been inactive
///   for longer than the window. A sponsor who just added funds shouldn't be
///   able to reclaim them before the inactivity window elapses from *that
///   deposit's* timestamp.
///
/// This policy ensures the inactivity window is measured from the most recent
/// meaningful interaction with the pool, whether that's a withdrawal (normal
/// operation), pool creation (pool lifecycle), or the deposit itself (sponsor
/// lifecycle).
fn last_pool_activity(pool: &MaintenancePool, deposit: &Deposit) -> u64 {
    pool.last_withdraw_at
        .max(pool.created_at)
        .max(deposit.timestamp)
}

fn require_admin(env: &Env) -> Result<Address, Error> {
    mergefi_common::require_admin::<DataKey>(env).ok_or(Error::NotInitialized)
}

fn require_oracle(env: &Env) -> Result<Address, Error> {
    mergefi_common::require_oracle::<DataKey>(env).ok_or(Error::NotInitialized)
}

fn is_paused(env: &Env) -> bool {
    env.storage()
        .instance()
        .get(&DataKey::Paused)
        .unwrap_or(false)
}

fn is_pool_closed(env: &Env, pool_id: u64) -> bool {
    env.storage()
        .persistent()
        .get(&DataKey::PoolClosed(pool_id))
        .unwrap_or(false)
}

fn extend_ttl(env: &Env, key: &DataKey) {
    mergefi_common::extend_ttl(env, key);
}
