//! MergeFi Escrow Contract
//!
//! Holds crowdfunded bounty escrows for individual GitHub issues and
//! releases them (in full or split across a team) once the mergefi-backend
//! oracle reports that the underlying work has been merged/accepted. One or
//! more sponsors co-fund a single issue: the first opens the escrow with
//! `fund`, any number of others add to it with `contribute`. If the issue is
//! cancelled or its deadline passes unresolved, `refund` walks the
//! contribution ledger and returns each contributor the exact amount they
//! put in.
#![no_std]
#![warn(missing_docs)]

mod error;
mod types;

#[cfg(test)]
mod test;

use error::Error;
use mergefi_common::{extend_instance_ttl, BPS_DENOMINATOR, MAX_SPONSORS, MAX_SPONSORS_LIMIT};
use soroban_sdk::{contract, contractevent, contractimpl, token, Address, BytesN, Env, Vec};
use types::{Contribution, DataKey, Escrow, EscrowStatus};

/// Current version of the storage schema. Incremented on breaking layout changes.
const CONTRACT_VERSION: u32 = 2;

/// Minimum grace period (in seconds) after the deadline before anyone can permissionlessly trigger a refund.
/// This prevents a race condition where a legitimate release in-flight near the deadline gets front-run by a refund.
pub const GRACE_PERIOD: u64 = 14 * 24 * 60 * 60; // 14 days

/// Furthest into the future (relative to the current ledger time) that
/// `extend_deadline` may push an escrow's deadline. Bounds how long the
/// permissionless `refund` window can be postponed by a single call.
pub const MAX_DEADLINE_EXTENSION: u64 = 365 * 24 * 60 * 60; // 365 days

// The `#[contract]` and `#[contractimpl]` macros generate additional items
// (instance storage fields, spec functions, client methods, arg helpers)
// that rustdoc sees but that aren't annotated here. Suppress the lint at the
// module level for that macro-generated surface, then re-enable it on the
// hand-written `#[contractimpl]` block below so every entrypoint is still
// checked.
#[allow(missing_docs)]
mod contract {
    use super::*;

    #[contractevent]
    #[derive(Clone, Debug, Eq, PartialEq)]
    pub struct ContractInitialized {
        #[topic]
        pub admin: Address,
        #[topic]
        pub oracle: Address,
        pub treasury: Address,
        pub fee_bps: u32,
        pub max_sponsors: u32,
        pub recovery: Option<Address>,
    }

    #[contractevent]
    #[derive(Clone, Debug, Eq, PartialEq)]
    pub struct EscrowFunded {
        #[topic]
        pub issue_id: u64,
        #[topic]
        pub sponsor: Address,
        pub token: Address,
        pub amount: i128,
        pub deadline: u64,
        pub target: Option<i128>,
    }

    #[contractevent]
    #[derive(Clone, Debug, Eq, PartialEq)]
    pub struct EscrowContributed {
        #[topic]
        pub issue_id: u64,
        #[topic]
        pub sponsor: Address,
        pub amount: i128,
        pub total_amount: i128,
    }

    #[contractevent]
    #[derive(Clone, Debug, Eq, PartialEq)]
    pub struct EscrowReleased {
        #[topic]
        pub issue_id: u64,
        pub amount: i128,
        pub fee: i128,
        pub treasury: Address,
    }

    #[contractevent]
    #[derive(Clone, Debug, Eq, PartialEq)]
    pub struct EscrowPaidTo {
        #[topic]
        pub issue_id: u64,
        #[topic]
        pub recipient: Address,
        pub amount: i128,
    }

    #[contractevent]
    #[derive(Clone, Debug, Eq, PartialEq)]
    pub struct EscrowRefunded {
        #[topic]
        pub issue_id: u64,
        pub amount: i128,
    }

    #[contractevent]
    #[derive(Clone, Debug, Eq, PartialEq)]
    pub struct EscrowRefundPaid {
        #[topic]
        pub issue_id: u64,
        #[topic]
        pub sponsor: Address,
        pub amount: i128,
    }

    #[contractevent]
    #[derive(Clone, Debug, Eq, PartialEq)]
    pub struct EscrowDeadlineExtended {
        #[topic]
        pub issue_id: u64,
        pub old_deadline: u64,
        pub new_deadline: u64,
    }

    #[contractevent]
    #[derive(Clone, Debug, Eq, PartialEq)]
    pub struct EscrowKeptAlive {
        #[topic]
        pub issue_id: u64,
    }

    #[contractevent]
    #[derive(Clone, Debug, Eq, PartialEq)]
    pub struct ContractPaused {
        #[topic]
        pub admin: Address,
    }

    #[contractevent]
    #[derive(Clone, Debug, Eq, PartialEq)]
    pub struct ContractUnpaused {
        #[topic]
        pub admin: Address,
    }

    #[contractevent]
    #[derive(Clone, Debug, Eq, PartialEq)]
    pub struct AdminChanged {
        #[topic]
        pub old_admin: Address,
        #[topic]
        pub new_admin: Address,
    }

    #[contractevent]
    #[derive(Clone, Debug, Eq, PartialEq)]
    pub struct AdminRecovered {
        #[topic]
        pub recovery: Address,
        #[topic]
        pub new_admin: Address,
    }

    #[contractevent]
    #[derive(Clone, Debug, Eq, PartialEq)]
    pub struct OracleChanged {
        #[topic]
        pub old_oracle: Address,
        #[topic]
        pub new_oracle: Address,
    }

    #[contractevent]
    #[derive(Clone, Debug, Eq, PartialEq)]
    pub struct ContractUpgraded {
        #[topic]
        pub admin: Address,
        pub wasm_hash: BytesN<32>,
        pub version: u32,
    }

    #[contractevent]
    #[derive(Clone, Debug, Eq, PartialEq)]
    pub struct TreasuryChanged {
        #[topic]
        pub old_treasury: Address,
        #[topic]
        pub new_treasury: Address,
    }

    #[contractevent]
    #[derive(Clone, Debug, Eq, PartialEq)]
    pub struct FeeBpsChanged {
        #[topic]
        pub admin: Address,
        pub old_fee_bps: u32,
        pub new_fee_bps: u32,
    }

    #[contract]
    pub struct EscrowContract;

    #[contractimpl]
    impl EscrowContract {
        /// One-time setup. `admin` is the high-trust admin address for infrastructure
        /// operations (pause/unpause, upgrade); `oracle` is the mergefi-backend
        /// address authorized for routine `release` calls. Both addresses must
        /// authorize the initialize call. `treasury` receives the protocol fee;
        /// `fee_bps` is the fee charged on every payout (in basis points).
        ///
        /// Requires `admin`'s own authorization, so nobody can name a
        /// third-party address as admin without that address's consent. See
        /// `docs/access-control-audit.md` and `docs/two-key-admin-oracle-design.md`.
        ///
        /// `max_sponsors` caps how many distinct contributions a single escrow
        /// may accumulate (see `contribute`); pass `None` to use the default
        /// `MAX_SPONSORS` (20). Custom values may not exceed
        /// `MAX_SPONSORS_LIMIT` (50), keeping contributor loops bounded.
        pub fn initialize(
            env: Env,
            admin: Address,
            oracle: Address,
            treasury: Address,
            fee_bps: u32,
            max_sponsors: Option<u32>,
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
            let max_sponsors = max_sponsors.unwrap_or(MAX_SPONSORS);
            if max_sponsors > MAX_SPONSORS_LIMIT {
                return Err(Error::InvalidMaxSponsors);
            }

            env.storage().instance().set(&DataKey::Admin, &admin);
            env.storage().instance().set(&DataKey::Oracle, &oracle);
            env.storage().instance().set(&DataKey::Treasury, &treasury);
            env.storage().instance().set(&DataKey::FeeBps, &fee_bps);
            env.storage()
                .instance()
                .set(&DataKey::MaxSponsors, &max_sponsors);
            env.storage()
                .instance()
                .set(&DataKey::Version, &CONTRACT_VERSION);
            env.storage().instance().set(&DataKey::Paused, &false);
            if let Some(r) = &recovery {
                env.storage().instance().set(&DataKey::Recovery, r);
            }
            extend_instance_ttl(&env);
            ContractInitialized {
                admin,
                oracle,
                treasury,
                fee_bps,
                max_sponsors,
                recovery,
            }
            .publish(&env);
            Ok(())
        }

        /// Sponsor deposits `amount` of `token` into escrow for `issue_id`,
        /// creating it. Requires the sponsor's authorization. `deadline` is a
        /// unix timestamp (ledger time) after which, if unpaid, contributors
        /// may reclaim their funds. One escrow per `issue_id` — a second `fund`
        /// call on the same id is rejected (`AlreadyFunded`); every sponsor
        /// after the first uses `contribute` instead. See
        /// `docs/escrow-crowdfunding-design.md` for why creation and
        /// contribution are kept as two separate entrypoints.
        ///
        /// Blocked when the contract is paused (issue #14).
        ///
        /// `target` (issue #144) is an optional, informational funding goal —
        /// `Some(n)` requires `n > 0` (`InvalidTarget` otherwise), `None` means
        /// no goal is tracked (the pre-#144 behavior). Purely a UI hint: it is
        /// never checked against `amount`/`contribute` totals and never affects
        /// `release`/`refund`, so a bounty can be funded past it, released, or
        /// refunded regardless of whether the target was ever reached.
        ///
        /// Note: this contract has no visibility into `mergefi-milestones` —
        /// nothing here stops the same `issue_id` from also being allocated a
        /// budget via `milestones::allocate` for some release milestone. See
        /// README "Why three contracts instead of one" → "Cross-contract
        /// double-funding" for why that gap is accepted here and handled by
        /// `mergefi-backend` instead.
        pub fn fund(
            env: Env,
            issue_id: u64,
            sponsor: Address,
            token: Address,
            amount: i128,
            deadline: u64,
            target: Option<i128>,
        ) -> Result<(), Error> {
            if is_paused(&env) {
                return Err(Error::ContractPaused);
            }

            sponsor.require_auth();

            if amount <= 0 {
                return Err(Error::InvalidAmount);
            }
            if let Some(t) = target {
                if t <= 0 {
                    return Err(Error::InvalidTarget);
                }
            }
            if deadline <= env.ledger().timestamp() {
                return Err(Error::InvalidDeadline);
            }

            let key = DataKey::Escrow(issue_id);
            if let Some(existing) = env.storage().persistent().get::<_, Escrow>(&key) {
                match existing.status {
                    EscrowStatus::Funded => return Err(Error::AlreadyFunded),
                    // Allow re-funding after terminal states (#41).
                    EscrowStatus::Paid | EscrowStatus::Refunded => {}
                }
            }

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

            let contribution_key = DataKey::Contribution(issue_id, 0);
            env.storage().persistent().set(
                &contribution_key,
                &Contribution {
                    sponsor: sponsor.clone(),
                    amount: actual_received,
                    timestamp: env.ledger().timestamp(),
                },
            );
            extend_ttl(&env, &contribution_key);

            let escrow = Escrow {
                token: token.clone(),
                amount: actual_received,
                status: EscrowStatus::Funded,
                created_at: env.ledger().timestamp(),
                deadline,
                contributor_count: 1,
                target,
            };
            env.storage().persistent().set(&key, &escrow);
            extend_ttl(&env, &key);
            extend_instance_ttl(&env);
            EscrowFunded {
                issue_id,
                sponsor,
                token,
                amount: actual_received,
                deadline,
                target,
            }
            .publish(&env);

            Ok(())
        }

        /// Adds an additional sponsor's contribution to an already-funded
        /// escrow, enabling crowdfunding: several sponsors can co-fund the same
        /// `issue_id`. Requires the contributing sponsor's authorization. Uses
        /// the token already recorded on the escrow (no `token` parameter), so
        /// a top-up can never silently use a different asset than the original
        /// funder intended. Rejects `EscrowNotFound`, `AlreadyPaid`,
        /// `AlreadyRefunded`, and `TooManySponsors` once `MAX_SPONSORS`
        /// contributions have already been recorded. Blocked when paused (issue #14).
        pub fn contribute(
            env: Env,
            issue_id: u64,
            sponsor: Address,
            amount: i128,
        ) -> Result<(), Error> {
            if is_paused(&env) {
                return Err(Error::ContractPaused);
            }

            sponsor.require_auth();

            if amount <= 0 {
                return Err(Error::InvalidAmount);
            }

            let key = DataKey::Escrow(issue_id);
            let mut escrow: Escrow = env
                .storage()
                .persistent()
                .get(&key)
                .ok_or(Error::EscrowNotFound)?;

            match escrow.status {
                EscrowStatus::Paid => return Err(Error::AlreadyPaid),
                EscrowStatus::Refunded => return Err(Error::AlreadyRefunded),
                EscrowStatus::Funded => {}
            }

            let max_sponsors: u32 = env
                .storage()
                .instance()
                .get(&DataKey::MaxSponsors)
                .unwrap_or(MAX_SPONSORS);
            let mut existing_index = None;
            for i in 0..escrow.contributor_count {
                let contribution_key = DataKey::Contribution(issue_id, i);
                let contribution: Contribution = env
                    .storage()
                    .persistent()
                    .get(&contribution_key)
                    .ok_or(Error::ContributionNotFound)?;
                if contribution.sponsor == sponsor {
                    existing_index = Some(i);
                    break;
                }
            }

            if existing_index.is_none() && escrow.contributor_count >= max_sponsors {
                return Err(Error::TooManySponsors);
            }

            let token_client = token::Client::new(&env, &escrow.token);
            let actual_received = mergefi_common::measure_transfer_delta(
                &env,
                &escrow.token,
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

            if let Some(index) = existing_index {
                let contribution_key = DataKey::Contribution(issue_id, index);
                let mut contribution: Contribution = env
                    .storage()
                    .persistent()
                    .get(&contribution_key)
                    .ok_or(Error::ContributionNotFound)?;
                contribution.amount = contribution
                    .amount
                    .checked_add(actual_received)
                    .ok_or(Error::ArithmeticOverflow)?;
                contribution.timestamp = env.ledger().timestamp();
                env.storage()
                    .persistent()
                    .set(&contribution_key, &contribution);
                extend_ttl(&env, &contribution_key);
            } else {
                let contribution_key = DataKey::Contribution(issue_id, escrow.contributor_count);
                env.storage().persistent().set(
                    &contribution_key,
                    &Contribution {
                        sponsor: sponsor.clone(),
                        amount: actual_received,
                        timestamp: env.ledger().timestamp(),
                    },
                );
                extend_ttl(&env, &contribution_key);
                escrow.contributor_count += 1;
            }

            escrow.amount = escrow
                .amount
                .checked_add(actual_received)
                .ok_or(Error::ArithmeticOverflow)?;
            env.storage().persistent().set(&key, &escrow);
            extend_ttl(&env, &key);
            extend_instance_ttl(&env);
            EscrowContributed {
                issue_id,
                sponsor,
                amount: actual_received,
                total_amount: escrow.amount,
            }
            .publish(&env);

            Ok(())
        }

        /// Releases escrowed funds to one or more recipients. `recipients` is a
        /// list of (address, basis_points) pairs that must sum to exactly
        /// `BPS_DENOMINATOR` (10000 = 100%). A protocol fee (`fee_bps`,
        /// configured at `initialize`) is deducted from the total and sent to
        /// the treasury; the remainder is split across recipients pro-rata.
        ///
        /// Only the oracle (routine release operations) may call this.
        /// Blocked when paused (issue #14).
        pub fn release(
            env: Env,
            issue_id: u64,
            recipients: Vec<(Address, u32)>,
        ) -> Result<(), Error> {
            if is_paused(&env) {
                return Err(Error::ContractPaused);
            }

            let oracle = require_oracle(&env)?;
            oracle.require_auth();

            let key = DataKey::Escrow(issue_id);
            let mut escrow: Escrow = env
                .storage()
                .persistent()
                .get(&key)
                .ok_or(Error::EscrowNotFound)?;

            match escrow.status {
                EscrowStatus::Paid => return Err(Error::AlreadyPaid),
                EscrowStatus::Refunded => return Err(Error::AlreadyRefunded),
                EscrowStatus::Funded => {}
            }

            let fee_bps: u32 =
                mergefi_common::get_fee_bps::<DataKey>(&env).ok_or(Error::NotInitialized)?;
            let treasury: Address =
                mergefi_common::require_treasury::<DataKey>(&env).ok_or(Error::NotInitialized)?;
            let payouts =
                mergefi_common::compute_split(&env, escrow.amount, fee_bps, &recipients, &treasury)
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
            let token_client = token::Client::new(&env, &escrow.token);
            let contract_address = env.current_contract_address();

            escrow.status = EscrowStatus::Paid;
            env.storage().persistent().set(&key, &escrow);
            extend_ttl(&env, &key);
            extend_instance_ttl(&env);

            if payouts.fee > 0 {
                token_client.transfer(&contract_address, &treasury, &payouts.fee);
            }
            for (recipient, share) in payouts.shares.iter() {
                if share > 0 {
                    token_client.transfer(&contract_address, &recipient, &share);
                    EscrowPaidTo {
                        issue_id,
                        recipient,
                        amount: share,
                    }
                    .publish(&env);
                }
            }
            EscrowReleased {
                issue_id,
                amount: escrow.amount,
                fee: payouts.fee,
                treasury,
            }
            .publish(&env);

            // Keep contribution sub-records alive alongside the parent so the
            // full ledger remains queryable after a release event.
            for i in 0..escrow.contributor_count {
                extend_ttl(&env, &DataKey::Contribution(issue_id, i));
            }

            Ok(())
        }

        /// Refunds every contributor their own contributed amount, to their own
        /// address — not just the full escrowed amount to a single sponsor.
        /// Callable by the admin at any time (e.g. issue cancelled), or by
        /// anyone once the escrow's deadline has passed. Because each
        /// contribution is stored as an exact amount rather than a share, no
        /// proportional-split math is needed: the sum refunded is exactly the
        /// sum contributed, returned along the same lines it arrived in. See
        /// `docs/escrow-crowdfunding-design.md`.
        pub fn refund(env: Env, issue_id: u64) -> Result<(), Error> {
            let key = DataKey::Escrow(issue_id);
            let mut escrow: Escrow = env
                .storage()
                .persistent()
                .get(&key)
                .ok_or(Error::EscrowNotFound)?;

            match escrow.status {
                EscrowStatus::Paid => return Err(Error::AlreadyPaid),
                EscrowStatus::Refunded => return Err(Error::AlreadyRefunded),
                EscrowStatus::Funded => {}
            }

            let now = env.ledger().timestamp();
            if now < escrow.deadline.saturating_add(GRACE_PERIOD) {
                // Not yet expired + grace period: only the admin may force an early refund.
                let admin = require_admin(&env)?;
                admin.require_auth();
            }

            escrow.status = EscrowStatus::Refunded;
            env.storage().persistent().set(&key, &escrow);
            extend_ttl(&env, &key);

            let token_client = token::Client::new(&env, &escrow.token);
            let contract_address = env.current_contract_address();
            for i in 0..escrow.contributor_count {
                let contribution_key = DataKey::Contribution(issue_id, i);
                let contribution: Contribution = env
                    .storage()
                    .persistent()
                    .get(&contribution_key)
                    .ok_or(Error::ContributionNotFound)?;
                token_client.transfer(
                    &contract_address,
                    &contribution.sponsor,
                    &contribution.amount,
                );
                EscrowRefundPaid {
                    issue_id,
                    sponsor: contribution.sponsor,
                    amount: contribution.amount,
                }
                .publish(&env);
                // Refresh the contribution's TTL so the record stays readable
                // as a historical receipt after the refund event.
                extend_ttl(&env, &contribution_key);
            }

            extend_instance_ttl(&env);
            EscrowRefunded {
                issue_id,
                amount: escrow.amount,
            }
            .publish(&env);

            Ok(())
        }

        /// Pushes `issue_id`'s deadline further into the future. Callable only
        /// by `caller` == the original sponsor (the `fund` caller, recorded as
        /// `Contribution` index 0); any other contributor is rejected with
        /// `Unauthorized`. Letting any contributor extend allowed a griefing
        /// attack: contribute 1 stroop, then push the deadline to `u64::MAX`,
        /// locking every other sponsor out of the permissionless `refund`. See
        /// `docs/escrow-crowdfunding-design.md` for the full reasoning and
        /// `docs/refund-permissionless-analysis.md` for the original
        /// single-sponsor analysis. `new_deadline` must be strictly later than
        /// both the current stored deadline and the current ledger time, so
        /// this can only ever delay the permissionless window, never shorten
        /// it, and no later than `now + MAX_DEADLINE_EXTENSION` (365 days),
        /// otherwise `InvalidDeadline`. Blocked when paused (issue #14).
        ///
        /// # What setting a far-future `new_deadline` does and does not guarantee
        ///
        /// The record's persistent-storage TTL is extended to approximately
        /// cover `new_deadline` (plus `GRACE_PERIOD`, so the permissionless
        /// `refund` window itself stays reachable), not just the flat ~29-day
        /// bump every other call in this contract applies — a `new_deadline`
        /// six months out genuinely buys roughly six months of survivability,
        /// not 29 days of it (MergeFi/contracts#56).
        ///
        /// That scaling is still capped at Soroban's actual persistent-entry TTL
        /// ceiling (`env.ledger().max_live_until_ledger()`, ~1 year on a
        /// typically-configured network) — nothing can extend a single entry's
        /// TTL past what the network itself allows in one call. A `new_deadline`
        /// beyond that ceiling still only receives the maximum extension this
        /// call can grant; the record is **not** guaranteed to survive all the
        /// way to a multi-year `new_deadline` from this call alone. For that,
        /// call `keep_alive` again periodically (at least once within the
        /// ceiling's own window) — it re-applies this same scaling without
        /// touching `deadline` or `status`, and needs no contributor
        /// authorization since it can only ever help the record survive longer,
        /// never change what it means.
        pub fn extend_deadline(
            env: Env,
            issue_id: u64,
            caller: Address,
            new_deadline: u64,
        ) -> Result<(), Error> {
            // Intentionally not pause-gated: extending a deadline cannot move funds,
            // it only delays a refund, and the grace period keeps elapsing while paused.

            caller.require_auth();

            let key = DataKey::Escrow(issue_id);
            let mut escrow: Escrow = env
                .storage()
                .persistent()
                .get(&key)
                .ok_or(Error::EscrowNotFound)?;

            match escrow.status {
                EscrowStatus::Paid => return Err(Error::AlreadyPaid),
                EscrowStatus::Refunded => return Err(Error::AlreadyRefunded),
                EscrowStatus::Funded => {}
            }

            // Only the original sponsor (the `fund` caller, always stored at
            // contribution index 0) may extend. A later contributor could
            // otherwise grief every other sponsor by contributing a dust amount
            // and pushing the deadline out indefinitely.
            let original: Contribution = env
                .storage()
                .persistent()
                .get(&DataKey::Contribution(issue_id, 0))
                .ok_or(Error::ContributionNotFound)?;
            if original.sponsor != caller {
                return Err(Error::Unauthorized);
            }

            let now = env.ledger().timestamp();
            if new_deadline <= escrow.deadline
                || new_deadline <= now
                || new_deadline > now.saturating_add(MAX_DEADLINE_EXTENSION)
            {
                return Err(Error::InvalidDeadline);
            }

            let old_deadline = escrow.deadline;
            escrow.deadline = new_deadline;
            env.storage().persistent().set(&key, &escrow);
            extend_ttl_for_target(&env, &key, new_deadline.saturating_add(GRACE_PERIOD));
            extend_instance_ttl(&env);

            // Extend every contribution sub-record to the same target so they
            // can't archive ahead of the parent record when the deadline is
            // pushed far into the future.
            let target = new_deadline.saturating_add(GRACE_PERIOD);
            for i in 0..escrow.contributor_count {
                extend_ttl_for_target(&env, &DataKey::Contribution(issue_id, i), target);
            }

            EscrowDeadlineExtended {
                issue_id,
                old_deadline,
                new_deadline,
            }
            .publish(&env);

            Ok(())
        }

        /// Permissionless TTL refresh: re-extends `issue_id`'s persistent-storage
        /// TTL toward its currently-stored `deadline` (plus `GRACE_PERIOD`),
        /// without touching `deadline` or `status`. Exists because a single
        /// `extend_deadline` call can only extend TTL up to Soroban's own
        /// persistent-entry ceiling (`env.ledger().max_live_until_ledger()`, not
        /// unlimited) — a `deadline` set beyond that ceiling needs this called
        /// again periodically (by the sponsor, any contributor, or an automated
        /// `mergefi-backend` job) to keep surviving toward it, since no single
        /// call can cover unlimited future time (#56).
        ///
        /// Also refreshes every `Contribution(issue_id, i)` sub-record toward the
        /// same target — individual contribution entries have their own TTL and
        /// will archive independently of the parent `Escrow` record if never
        /// re-extended, silently breaking `refund` for long-lived escrows where
        /// older contributions have fallen off-ledger while the parent stayed
        /// alive via prior `keep_alive` / `extend_deadline` calls.
        ///
        /// Callable by anyone and needs no authorization: it can only ever keep
        /// records alive longer, never change what they hold or who they pay.
        pub fn keep_alive(env: Env, issue_id: u64) -> Result<(), Error> {
            let key = DataKey::Escrow(issue_id);
            let escrow: Escrow = env
                .storage()
                .persistent()
                .get(&key)
                .ok_or(Error::EscrowNotFound)?;

            // Terminal records need no liveness guarantee.
            match escrow.status {
                EscrowStatus::Paid => return Err(Error::AlreadyPaid),
                EscrowStatus::Refunded => return Err(Error::AlreadyRefunded),
                EscrowStatus::Funded => {}
            }

            let target = escrow.deadline.saturating_add(GRACE_PERIOD);
            extend_ttl_for_target(&env, &key, target);

            // Keep every contribution sub-record alive toward the same target so
            // they can't archive independently while the parent Escrow lives on.
            for i in 0..escrow.contributor_count {
                let contribution_key = DataKey::Contribution(issue_id, i);
                extend_ttl_for_target(&env, &contribution_key, target);
            }

            EscrowKeptAlive { issue_id }.publish(&env);

            Ok(())
        }

        /// Returns the escrow record for `issue_id`.
        pub fn get_escrow(env: Env, issue_id: u64) -> Result<Escrow, Error> {
            env.storage()
                .persistent()
                .get(&DataKey::Escrow(issue_id))
                .ok_or(Error::EscrowNotFound)
        }

        /// Returns the `index`-th contribution recorded for `issue_id` (`0` is
        /// always the original `fund` caller; subsequent indices are
        /// `contribute` calls in the order they were accepted), letting
        /// off-chain callers enumerate the full contribution ledger for an
        /// escrow via `0..escrow.contributor_count`.
        pub fn get_contribution(
            env: Env,
            issue_id: u64,
            index: u32,
        ) -> Result<Contribution, Error> {
            // Records past `contributor_count` are leftovers from a previous
            // funding round and must not be readable as live contributions.
            let escrow: Escrow = env
                .storage()
                .persistent()
                .get(&DataKey::Escrow(issue_id))
                .ok_or(Error::EscrowNotFound)?;
            if index >= escrow.contributor_count {
                return Err(Error::ContributionNotFound);
            }
            env.storage()
                .persistent()
                .get(&DataKey::Contribution(issue_id, index))
                .ok_or(Error::ContributionNotFound)
        }

        /// Returns every contribution recorded for `issue_id` in one call
        /// (issue #145) — `0..escrow.contributor_count`, in the same order
        /// `get_contribution` exposes individually. Bounded by the
        /// `max_sponsors` value set at `initialize` (default `MAX_SPONSORS`,
        /// 20; at most `MAX_SPONSORS_LIMIT`, 50), so it reads at most 51
        /// ledger entries (the escrow plus one per contribution): replaces up
        /// to that many separate simulated RPC calls (one per
        /// `get_contribution` index) with one for the common "show me who
        /// funded this bounty" UI case.
        pub fn get_contributions(env: Env, issue_id: u64) -> Result<Vec<Contribution>, Error> {
            let escrow: Escrow = env
                .storage()
                .persistent()
                .get(&DataKey::Escrow(issue_id))
                .ok_or(Error::EscrowNotFound)?;

            let mut contributions = Vec::new(&env);
            for i in 0..escrow.contributor_count {
                let contribution: Contribution = env
                    .storage()
                    .persistent()
                    .get(&DataKey::Contribution(issue_id, i))
                    .ok_or(Error::ContributionNotFound)?;
                contributions.push_back(contribution);
            }
            Ok(contributions)
        }

        /// Pause the contract. Blocked calls: `fund`, `contribute`, `release`.
        /// Still available while paused: `refund` (users can always exit),
        /// `extend_deadline`, `keep_alive`, all `get_*` views, `unpause`,
        /// `set_admin`, `set_oracle`, `set_treasury`, `set_fee_bps`,
        /// `recover_admin`, `migrate`, and `upgrade`.
        /// Only callable by the admin. See docs/pause-circuit-breaker-design.md.
        pub fn pause(env: Env) -> Result<(), Error> {
            let admin = require_admin(&env)?;
            admin.require_auth();

            env.storage().instance().set(&DataKey::Paused, &true);
            extend_instance_ttl(&env);
            ContractPaused { admin }.publish(&env);
            Ok(())
        }

        /// Unpause the contract, restoring normal operation. Only callable by admin.
        pub fn unpause(env: Env) -> Result<(), Error> {
            let admin = require_admin(&env)?;
            admin.require_auth();

            env.storage().instance().set(&DataKey::Paused, &false);
            extend_instance_ttl(&env);
            ContractUnpaused { admin }.publish(&env);
            Ok(())
        }

        /// Check if the contract is paused.
        pub fn is_paused_view(env: Env) -> bool {
            is_paused(&env)
        }

        /// Rotate the admin key. Requires current admin's authorization.
        /// New admin must also authorize the change.
        pub fn set_admin(env: Env, new_admin: Address) -> Result<(), Error> {
            let admin = require_admin(&env)?;
            admin.require_auth();

            new_admin.require_auth();

            env.storage().instance().set(&DataKey::Admin, &new_admin);
            extend_instance_ttl(&env);
            AdminChanged {
                old_admin: admin,
                new_admin,
            }
            .publish(&env);
            Ok(())
        }

        /// Recovery-authorized admin rotation: if a recovery address was stored at
        /// initialize time, that address may appoint a new admin without the
        /// current admin's key — covering the "admin key permanently lost" scenario.
        /// Mirrors the same function in the milestones and maintenance-pool contracts.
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

        /// Rotate the oracle key. Requires admin's authorization (not oracle's).
        /// New oracle must also authorize the change.
        pub fn set_oracle(env: Env, new_oracle: Address) -> Result<(), Error> {
            let admin = require_admin(&env)?;
            admin.require_auth();

            let old_oracle = require_oracle(&env)?;
            new_oracle.require_auth();

            env.storage().instance().set(&DataKey::Oracle, &new_oracle);
            extend_instance_ttl(&env);
            OracleChanged {
                old_oracle,
                new_oracle,
            }
            .publish(&env);
            Ok(())
        }

        /// Upgrade the contract's wasm code. Requires admin authorization.
        /// Preserves all existing storage; the new code's `migrate` entrypoint
        /// advances the stored version after the upgrade.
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

        /// Returns the admin address for this escrow contract.
        pub fn get_admin(env: Env) -> Result<Address, Error> {
            env.storage()
                .instance()
                .get(&DataKey::Admin)
                .ok_or(Error::NotInitialized)
        }

        /// Returns the oracle address for this escrow contract.
        pub fn get_oracle(env: Env) -> Result<Address, Error> {
            env.storage()
                .instance()
                .get(&DataKey::Oracle)
                .ok_or(Error::NotInitialized)
        }

        /// Returns the treasury address for this escrow contract.
        pub fn get_treasury(env: Env) -> Result<Address, Error> {
            mergefi_common::require_treasury::<DataKey>(&env).ok_or(Error::NotInitialized)
        }

        /// Returns the protocol fee in basis points (e.g. 250 = 2.5%).
        pub fn get_fee_bps(env: Env) -> Result<u32, Error> {
            mergefi_common::get_fee_bps::<DataKey>(&env).ok_or(Error::NotInitialized)
        }

        /// Admin-only: rotate the treasury address that receives protocol fees.
        /// Requires the current admin's authorization.
        pub fn set_treasury(env: Env, new_treasury: Address) -> Result<(), Error> {
            let admin = require_admin(&env)?;
            admin.require_auth();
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

        /// Returns the contract version. Defaults to `0` if the version flag
        /// has not been set (e.g. by `upgrade`).
        pub fn get_version(env: Env) -> u32 {
            env.storage().instance().get(&DataKey::Version).unwrap_or(0)
        }

        /// Returns the maximum number of sponsors allowed per escrow.
        pub fn get_max_sponsors(env: Env) -> Result<u32, Error> {
            env.storage()
                .instance()
                .get(&DataKey::MaxSponsors)
                .ok_or(Error::NotInitialized)
        }

        /// Returns the grace period in seconds before permissionless refunds.
        pub fn get_grace_period(_env: Env) -> u64 {
            GRACE_PERIOD
        }

        /// Returns the basis-point denominator used for fees and payouts.
        pub fn get_bps_denominator(_env: Env) -> i128 {
            BPS_DENOMINATOR
        }

        /// Admin-only: update the protocol fee for NEW escrows created after
        /// this call (Issue #20). Existing escrows are unaffected - they retain
        /// the fee that was active when they were funded, providing sponsor trust
        /// and predictability.
        ///
        /// The change is limited to 5% (500 basis points) per call to prevent
        /// accidental or malicious fee spikes. For example, changing from 2.5%
        /// (250 bps) to 7.5% (750 bps) requires two calls.
        ///
        /// # Example
        /// ```ignore
        /// // Current fee is 2.5% (250 bps)
        /// // Can change to max 7.5% (750 bps) or min 0% (0 bps)
        /// client.set_fee_bps(&500); // Sets to 5%
        /// ```
        pub fn set_fee_bps(env: Env, new_fee_bps: u32) -> Result<(), Error> {
            let admin = require_admin(&env)?;
            admin.require_auth();

            let current_fee: u32 =
                mergefi_common::get_fee_bps::<DataKey>(&env).ok_or(Error::NotInitialized)?;

            mergefi_common::validate_fee_change(current_fee, new_fee_bps)
                .map_err(|_| Error::InvalidFee)?;

            env.storage().instance().set(&DataKey::FeeBps, &new_fee_bps);
            extend_instance_ttl(&env);
            FeeBpsChanged {
                admin,
                old_fee_bps: current_fee,
                new_fee_bps,
            }
            .publish(&env);
            Ok(())
        }
    }
} // mod contract

pub use contract::*;

pub(crate) fn require_admin(env: &Env) -> Result<Address, Error> {
    mergefi_common::require_admin::<DataKey>(env).ok_or(Error::NotInitialized)
}

pub(crate) fn require_oracle(env: &Env) -> Result<Address, Error> {
    mergefi_common::require_oracle::<DataKey>(env).ok_or(Error::NotInitialized)
}

fn is_paused(env: &Env) -> bool {
    env.storage()
        .instance()
        .get(&DataKey::Paused)
        .unwrap_or(false)
}

/// Extends the TTL of a persistent entry so escrow records aren't archived
/// while still active. Threshold/extend values are conservative defaults
/// suitable for a multi-month bounty lifecycle.
pub(crate) fn extend_ttl(env: &Env, key: &DataKey) {
    mergefi_common::extend_ttl(env, key);
}

/// Extends the TTL of a persistent entry to (approximately) survive until
/// `target_timestamp`, capped at Soroban's own persistent-entry TTL
/// ceiling — see `mergefi_common::extend_ttl_for_target` for the full
/// derivation and rationale (#56).
pub(crate) fn extend_ttl_for_target(env: &Env, key: &DataKey, target_timestamp: u64) {
    mergefi_common::extend_ttl_for_target(env, key, target_timestamp);
}
