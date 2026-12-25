# MergeFi Contracts

**Where Open Source Meets Finance.**

MergeFi lets sponsors fund open-source work, maintainers turn GitHub issues
into paid bounties, and contributors get paid automatically when their work
is merged. GitHub stays the system of record for *code* — who opened what,
who merged what, what got approved. This repository is the *financial
layer*: a set of Soroban smart contracts on the Stellar network that hold
sponsor funds in escrow and release them according to rules that a
trusted, off-chain oracle (the sibling `mergefi-backend` service) reports.

Flow, end to end:

1. A sponsor funds a GitHub issue (or a milestone, or a repo's ongoing
   maintenance pool) by depositing a Stellar token into one of these
   contracts.
2. A maintainer marks the issue as bounty-eligible and a contributor does
   the work, exactly as they would on any other GitHub project.
3. `mergefi-backend` watches GitHub webhooks. When it sees the PR
   referencing the issue get merged/accepted, it calls `release` (or
   `release_issue`, or `withdraw`) on the relevant contract, authenticated
   as the contract's configured admin/oracle address.
4. The contract pays the contributor(s) — split across a team if the
   bounty had multiple collaborators — deducts a small protocol fee to the
   treasury, and marks the escrow as paid. Double-payment and
   already-refunded states are rejected at the contract level, so the
   worst the backend can do is retry a call safely.
5. If an issue is cancelled or nobody finishes the work before its
   deadline, the sponsor (or, after expiry, anyone) can trigger a refund.

GitHub remains the source of truth for *whether work happened*. These
contracts are deliberately dumb about that — they only know what the
oracle tells them — and focus entirely on holding and moving money
correctly.

## Why three contracts instead of one

The spec allows team-splits/milestones to be either separate contracts or
modules in one. This repo ships them as **three independent contract
crates** — `mergefi-escrow`, `mergefi-milestones`, `mergefi-maintenance-pool`
— reasoning:

- **Different lifecycles.** An escrow is single-issue, single-payout,
  bounded by a deadline. A milestone is a lump sum sliced across many
  issues in a release, closed once. A maintenance pool is open-ended and
  repeatedly topped up — it never "finishes." Cramming all three into one
  contract's storage model would mean one bloated `DataKey` enum and a lot
  of variants that don't apply to most calls.
- **Independent upgrade/audit surface.** If a bug is found in milestone
  allocation logic, you can fix and redeploy that contract without
  touching escrow funds that are mid-flight.
- **Team-splits are not a separate contract.** They're a parameter shape
  (`Vec<(Address, u32 basis_points)>`) accepted by `release` /
  `release_issue` in both the escrow and milestone contracts. A single
  bounty and a team bounty are the same code path; the only difference is
  how many recipients are in the vector.

The tradeoff: the basis-point split math and fee-deduction logic
(`compute_split`) is duplicated between `mergefi-escrow` and
`mergefi-milestones` rather than shared via a common library crate. For a
codebase this size the duplication is small and readable; the natural
next step if it grows is to extract a `mergefi-common` crate with shared
types/helpers, imported as a normal (non-contract) Rust dependency by each
contract crate. Noted under Roadmap.

### Cross-contract double-funding

Independence has a cost this section didn't previously name: **the three
contracts share no registry and never call each other**, so nothing
on-chain stops the same `issue_id` from being funded twice through two
different instruments — once via `escrow::fund(issue_id, ...)` and again
via `milestones::allocate(milestone_id, issue_id, ...)` for some release
milestone. Neither contract's storage namespace (`DataKey` in
`contracts/escrow/src/types.rs` vs `contracts/milestones/src/types.rs`)
overlaps with the other's, and neither contains a contract-id reference to,
or `Env::invoke_contract` call into, the other. Both can independently
reach `release`/`release_issue` and pay out in full for what is, off
GitHub, a single piece of work being compensated twice.

Three ways to close or accept this gap were considered:

- **A shared on-chain registry contract** — a fourth, minimal contract
  whose only job is "claim `issue_id` X for contract Y," called by `fund`
  and `allocate` before either proceeds. This closes the gap on-chain,
  but reintroduces the cross-contract calls this design otherwise avoids
  everywhere else, and makes all three contracts' liveness depend on a
  fourth one — exactly the coupling the "Independent upgrade/audit
  surface" reasoning above argues against.
- **A shared library crate with a common `DataKey` convention** — lower
  coupling than a live registry contract, but doesn't actually close the
  gap by itself: without a cross-contract call (or a single shared
  storage instance both contracts write to, which reintroduces the
  coupling above by another name), a shared *type* doesn't stop two
  independently-deployed contract instances from writing incompatible
  state that neither can see the other wrote.
- **Accept the gap on-chain; mitigate at the backend layer.**
  `mergefi-backend` already watches every `fund` and `allocate` call as
  the system of record for GitHub state, so it's the one component with
  a natural, already-required view of "is this issue committed anywhere"
  — and can refuse to originate a second commitment for an `issue_id` it
  already tracks as funded or allocated. No new contract, no new
  coupling.

**Decision: the third option.** It's the one actually consistent with
this section's own reasoning above — independence was chosen
deliberately, and a shared registry, on-chain or otherwise, reintroduces
the exact coupling that tradeoff was meant to avoid. The contracts
themselves make **no attempt to detect this collision**; `mergefi-backend`
is responsible for refusing to originate a second commitment for an
`issue_id` it already has on record as funded or allocated by either
contract. This is a known, accepted limitation of the independent-
contracts design, not an oversight: if `mergefi-backend`'s own database is
ever wrong, out of sync, or bypassed, nothing on-chain provides a second
line of defense against the same issue being paid out twice through two
different instruments. See the within-`mergefi-milestones`
double-allocation gap (narrower, single-contract-scoped, and fixable
independently of this cross-contract question) for the more contained
sibling of this issue.

### Split rounding and dust

Team payouts use integer token amounts, so `distributable * bps / 10000`
can leave rounding dust. Earlier versions assigned all accumulated dust to
the final recipient in the caller-supplied vector. That avoided stranded
funds, but made recipient order economically relevant.

`compute_split` now uses a largest-remainder allocation in both escrow and
milestone releases:

- each recipient first receives `floor(distributable * bps / 10000)`;
- the remaining dust is always less than `recipients.len()` token-minor
  units, because the basis points sum to exactly 10000;
- those units are assigned to the largest fractional remainders, with
  stable input-order tie-breaking.

This preserves the invariant that `sum(shares) == distributable` without
systematically rewarding the final recipient.

## Contracts

### 1. `contracts/escrow` — `mergefi-escrow`

Core single-issue bounty escrow.

```rust
fn initialize(env, admin: Address, oracle: Address, treasury: Address, fee_bps: u32, max_sponsors: Option<u32>) -> Result<(), Error>;
fn fund(env, issue_id: u64, sponsor: Address, token: Address, amount: i128, deadline: u64, target: Option<i128>) -> Result<(), Error>;
fn contribute(env, issue_id: u64, sponsor: Address, amount: i128) -> Result<(), Error>;
fn release(env, issue_id: u64, recipients: Vec<(Address, u32)>) -> Result<(), Error>;
fn refund(env, issue_id: u64) -> Result<(), Error>;
fn extend_deadline(env, issue_id: u64, caller: Address, new_deadline: u64) -> Result<(), Error>;
fn keep_alive(env, issue_id: u64) -> Result<(), Error>;
fn pause(env) -> Result<(), Error>;
fn unpause(env) -> Result<(), Error>;
fn is_paused_view(env) -> bool;
fn upgrade(env, new_wasm_hash: BytesN<32>) -> Result<(), Error>;
fn migrate(env, from_version: u32) -> Result<(), Error>;
fn get_escrow(env, issue_id: u64) -> Result<Escrow, Error>;
fn get_contribution(env, issue_id: u64, index: u32) -> Result<Contribution, Error>;
fn get_contributions(env, issue_id: u64) -> Result<Vec<Contribution>, Error>;
fn get_admin(env) -> Result<Address, Error>;
fn get_oracle(env) -> Result<Address, Error>;
fn get_treasury(env) -> Result<Address, Error>;
fn get_fee_bps(env) -> Result<u32, Error>;
fn set_fee_bps(env, new_fee_bps: u32) -> Result<(), Error>;
fn get_version(env) -> u32;
fn get_max_sponsors(env) -> Result<u32, Error>;
fn set_admin(env, new_admin: Address) -> Result<(), Error>;
fn set_oracle(env, new_oracle: Address) -> Result<(), Error>;
fn set_treasury(env, new_treasury: Address) -> Result<(), Error>;
```

- `fund`: `sponsor.require_auth()`. Transfers `amount` of `token` from the
  sponsor into the contract and *creates* the escrow. One escrow per
  `issue_id` — a second `fund` call on the same id is rejected
  (`AlreadyFunded`); every sponsor after the first uses `contribute`
  instead.
- `contribute`: `sponsor.require_auth()`. Adds an additional sponsor's
  funds to an already-`fund`ed escrow — this is how crowdfunding a single
  `issue_id` across several sponsors works. Uses the token already
  recorded on the escrow (no `token` param, so a top-up can't silently use
  a different asset). Each contribution is recorded individually
  (`Contribution { sponsor, amount }`, queryable via `get_contribution`)
  so `refund` can return each sponsor's own amount to their own address.
  Capped at `max_sponsors` (an optional `initialize` parameter, defaulting
  to `MAX_SPONSORS`, 20, and limited to 50) distinct contributions per escrow
  (`TooManySponsors` otherwise). Rejects `AlreadyPaid` / `AlreadyRefunded`.
  See `docs/escrow-crowdfunding-design.md` for the full design reasoning.
- `release`: oracle-only (`require_auth` on the stored oracle address).
  `recipients` basis points must sum to exactly 10000 or the
  call is rejected (`InvalidSplit`) — this is how team-bounty payouts
  work, a single recipient at 10000 bps is just the single-payee case.
  Deducts `fee_bps` off the top to the treasury, splits the rest
  pro-rata, with rounding dust distributed by largest remainder across
  recipients so no dust is stranded in the contract. Pays out the full crowdfunded
  total (`escrow.amount`, the sum of every contribution) regardless of
  how many sponsors contributed. Rejects `AlreadyPaid` / `AlreadyRefunded`.
- `refund`: every contributor gets back exactly what *they* put in, to
  their own address — not an even split and not the full amount to a
  single sponsor. Callable by the admin at any time (e.g. issue
  cancelled), or by *anyone* once `deadline` has passed — refund is
  sponsor-protective, so it deliberately doesn't require any contributor's
  own signature. Rejects `AlreadyPaid` / `AlreadyRefunded`. See
  `docs/refund-permissionless-analysis.md` for the economics/griefing
  analysis of the permissionless path.
- `extend_deadline`: `caller.require_auth()`, and `caller` must be the
  original sponsor (the `fund` caller, recorded as contribution index 0) —
  any other contributor is rejected with `Unauthorized`, so someone who
  contributes a dust amount cannot push the deadline out and lock every
  other sponsor out of the permissionless `refund`. `new_deadline` must be
  strictly later than both the stored deadline and the current ledger
  time, and no later than `now + MAX_DEADLINE_EXTENSION` (365 days) —
  `InvalidDeadline` otherwise. Rejects `AlreadyPaid` / `AlreadyRefunded`.
  See `docs/escrow-crowdfunding-design.md` for why only the original
  sponsor can extend. The record's persistent-storage TTL is scaled to (approximately)
  cover `new_deadline`, not just the flat ~29-day bump every other call
  applies — see "Data models" → "Storage & TTL" below for what that does
  and does not guarantee for a very far-future deadline.
- `keep_alive`: no authorization required — callable by anyone (the
  sponsor, a contributor, or an automated `mergefi-backend` job), and
  touches only the record's TTL, never `deadline` or `status`. Re-applies
  the same TTL scaling `extend_deadline` does, toward the record's
  *currently-stored* `deadline`. Exists because a single TTL-extension call
  is capped at Soroban's own persistent-entry ceiling (~1 year on a
  typically-configured network) — a `deadline` set beyond that ceiling
  needs this called again periodically to keep surviving toward it, since
  no single call can cover unlimited future time.

### 2. `contracts/milestones` — `mergefi-milestones`

Lump-sum budget shared across the issues in a release.

```rust
fn initialize(env, admin: Address, oracle: Address, treasury: Address, fee_bps: u32, max_sponsors: Option<u32>, recovery: Option<Address>) -> Result<(), Error>;
fn create_milestone(env, milestone_id: u64, sponsor: Address, token: Address, total_budget: i128) -> Result<(), Error>;
fn contribute(env, milestone_id: u64, sponsor: Address, amount: i128) -> Result<(), Error>;
fn allocate(env, milestone_id: u64, issue_id: u64, amount: i128) -> Result<(), Error>;
fn deallocate(env, milestone_id: u64, issue_id: u64) -> Result<(), Error>;
fn release_issue(env, milestone_id: u64, issue_id: u64, recipients: Vec<(Address, u32)>) -> Result<(), Error>;
fn cancel_milestone(env, milestone_id: u64) -> Result<(), Error>;
fn cancel_milestone_after_deadline(env, milestone_id: u64) -> Result<(), Error>;
fn keep_alive(env, milestone_id: u64) -> Result<(), Error>;
fn pause(env) -> Result<(), Error>;
fn unpause(env) -> Result<(), Error>;
fn is_paused_view(env) -> bool;
fn upgrade(env, new_wasm_hash: BytesN<32>) -> Result<(), Error>;
fn migrate(env, from_version: u32) -> Result<(), Error>;
fn get_milestone(env, milestone_id: u64) -> Result<Milestone, Error>;
fn get_issue_status(env, milestone_id: u64, issue_id: u64) -> Result<IssueStatus, Error>;
fn get_contribution(env, milestone_id: u64, index: u32) -> Result<Contribution, Error>;
fn get_contributions(env, milestone_id: u64) -> Result<Vec<Contribution>, Error>;
fn get_admin(env) -> Result<Address, Error>;
fn get_oracle(env) -> Result<Address, Error>;
fn get_treasury(env) -> Result<Address, Error>;
fn get_fee_bps(env) -> Result<u32, Error>;
fn set_fee_bps(env, new_fee_bps: u32) -> Result<(), Error>;
fn get_version(env) -> u32;
fn get_max_sponsors(env) -> Result<u32, Error>;
fn set_admin(env, new_admin: Address) -> Result<(), Error>;
fn set_oracle(env, new_oracle: Address) -> Result<(), Error>;
fn recover_admin(env, new_admin: Address) -> Result<(), Error>;
fn set_treasury(env, new_treasury: Address) -> Result<(), Error>;
```

- `create_milestone`: the original sponsor deposits `total_budget` once;
  the pool starts fully unallocated (`remaining_budget == total_budget`).
  One milestone per `milestone_id` — a second `create_milestone` on the
  same id is rejected; every sponsor after the first uses `contribute`
  instead.
- `contribute`: `sponsor.require_auth()`. Adds an additional sponsor's
  funds to an already-`create_milestone`d pool — this is how crowdfunding
  a release across several sponsors works. Uses the token already
  recorded on the milestone (no `token` param, so a top-up can't silently
  use a different asset). New funds arrive unallocated, so both
  `total_budget` and `remaining_budget` grow by the contribution. Each
  contribution is recorded individually (`Contribution { sponsor, amount
  }`, queryable via `get_contribution`, with the original funder always
  at index 0) so a cancellation refund can return each sponsor's
  proportional share to their own address. Capped at `max_sponsors` (an
  optional `initialize` parameter, defaulting to `MAX_SPONSORS`, 20) and
  limited to 50 distinct contributions per milestone (`TooManySponsors`
  otherwise).
  Rejects `MilestoneClosed`. See
  `docs/milestones-crowdfunding-design.md` for the full design reasoning.
- `allocate`: admin-only. Reserves a slice of `remaining_budget` for a
  specific `issue_id`. Over-allocating past what's left is rejected
  (`OverAllocation`); allocating an issue twice is rejected
  (`IssueAlreadyAllocated`).
- `release_issue`: oracle-only, same split/fee mechanics as escrow's
  `release`, but draws from the issue's pre-reserved allocation rather
  than a fresh deposit. Rejects double release (`IssueAlreadyReleased`).
- `cancel_milestone`: admin-only. Refunds whatever is left in
  `remaining_budget` (i.e. never allocated) back to the contributors **in
  proportion to what each one put in** — `remaining_budget *
  contribution / total_budget`, with largest-remainder rounding so no
  dust is stranded — and closes the milestone; already-released issues
  are unaffected since their funds already left the contract. A
  single-sponsor milestone is the degenerate case (the whole remainder
  goes back to the one sponsor, as before). See
  `docs/milestones-crowdfunding-design.md` for the proportional
  accounting and why it stays correct across allocate/release cycles.

### 3. `contracts/maintenance-pool` — `mergefi-maintenance-pool`

Recurring, open-ended funding tied to a repo/org rather than one issue.

```rust
fn initialize(env, admin: Address, oracle: Address, treasury: Address, fee_bps: u32, recovery: Option<Address>) -> Result<(), Error>;
fn deposit(env, pool_id: u64, sponsor: Address, token: Address, amount: i128) -> Result<(), Error>;
fn withdraw(env, pool_id: u64, recipient: Address, amount: i128) -> Result<(), Error>;
fn reclaim_deposit(env, pool_id: u64, deposit_index: u32, sponsor: Address) -> Result<(), Error>;
fn keep_alive(env, pool_id: u64) -> Result<(), Error>;
fn sweep(env, pool_id: u64, recipient: Address) -> Result<(), Error>;
fn pause(env) -> Result<(), Error>;
fn unpause(env) -> Result<(), Error>;
fn is_paused_view(env) -> bool;
fn upgrade(env, new_wasm_hash: BytesN<32>) -> Result<(), Error>;
fn migrate(env, from_version: u32) -> Result<(), Error>;
fn get_pool(env, pool_id: u64) -> Result<MaintenancePool, Error>;
fn get_deposit(env, pool_id: u64, index: u32) -> Result<Deposit, Error>;
fn get_deposit_index(env, pool_id: u64, sponsor: Address) -> Result<Option<u32>, Error>;
fn get_admin(env) -> Result<Address, Error>;
fn get_oracle(env) -> Result<Address, Error>;
fn get_treasury(env) -> Result<Address, Error>;
fn get_fee_bps(env) -> Result<u32, Error>;
fn get_version(env) -> u32;
fn set_admin(env, new_admin: Address) -> Result<(), Error>;
fn set_oracle(env, new_oracle: Address) -> Result<(), Error>;
fn recover_admin(env, new_admin: Address) -> Result<(), Error>;
fn set_treasury(env, new_treasury: Address) -> Result<(), Error>;
fn recover_admin(env, new_admin: Address) -> Result<(), Error>;
fn set_treasury(env, new_treasury: Address) -> Result<(), Error>;
fn is_paused_view(env) -> bool;
```

- `pool_id` is an off-chain-assigned identifier for a repo or org (e.g. a
  hash of `owner/repo`, minted by `mergefi-backend`) — not tied to any
  single issue.
- `deposit`: any sponsor can call repeatedly; the pool is created
  implicitly on first deposit. All deposits after the first must use the
  same `token` (`TokenMismatch` otherwise). Every deposit is recorded
  (`Deposit { sponsor, amount, timestamp }`, indexed by an incrementing
  counter) so the full contribution history is queryable.
- `withdraw`: oracle-only — the backend authorizes a maintainer draw-down
  for completed maintenance work (this is *not* tied to a specific PR
  merge the way escrow/milestones are; it's off-chain-adjudicated
  "maintenance credit"). Deducts the fee, rejects if `amount` exceeds the
  pool's current balance (`InsufficientBalance`).
- `recover_admin`: recovery-address-only — if a `recovery` address was
  supplied at `initialize`, that address may appoint a new admin. Covers
  the "admin key permanently lost" scenario without requiring an upgrade.
- `set_treasury`: admin-only — updates the treasury address that receives
  the protocol fee on each `withdraw` call.
- `is_paused_view`: read-only — returns `true` when the contract is
  paused (i.e. `pause` has been called and `unpause` has not). Unlike
  `pause`/`unpause` this does not require admin authorization.
- `get_deposit_index`: returns the slot index of `sponsor`'s existing
  deposit in `pool_id`, or `None` if the sponsor has no deposit yet.
  Clients can use this before calling `deposit` to check whether the
  sponsor already has a deposit (existing sponsors can always top up,
  even at capacity) and, combined with `pool.deposit_count >=
  MAX_DEPOSITS`, to predict a `TooManyDeposits` failure ahead of time.
- `get_deposit_index`: read-only — looks up whether `sponsor` already has a
  deposit recorded in `pool_id`, returning `Some(index)` (usable with
  `get_deposit`) if so, or `None` if they have not deposited yet. Since
  `deposit` upserts by sponsor (one `Deposit` record per sponsor per pool)
  and a pool is capped at `MAX_DEPOSITS` distinct sponsors, clients can
  call this before depositing to predict whether a new-sponsor `deposit`
  call would fail with `TooManyDeposits`.
- `create_pool(pool_id, creator, token)`: must be called once before any
  `deposit` against that `pool_id` (#812). Before this was added, a pool
  was created implicitly by its first deposit, so a typo'd `pool_id`
  could silently fund a brand-new pool instead of the intended one;
  `deposit` now rejects an unknown `pool_id` with `PoolNotFound` instead.
  In practice the backend creates the pool for a repo/org once
  (creator-authorized) before any sponsor can deposit into it.
- `set_withdraw_cap(cap_bps)` / `get_withdraw_cap()`: admin-only per-call
  withdraw cap (#815), in basis points of the pool's *current* balance
  (e.g. `2500` = at most 25% of the balance per `withdraw` call). Defaults
  to no cap (`None`) until an admin sets one; pass `None` to clear it.
  This bounds how much a single `withdraw` call can move if the oracle
  key is ever compromised — a malicious oracle is limited to the
  configured fraction per call rather than the whole pool at once.

### When can sponsors get money back?

Each contract has an admin-gated path that works at any time and a
permissionless fallback that opens only after a fixed delay, so sponsors
are protected even if the admin goes unresponsive. Funds on every path go
back to the addresses on record — never to the caller.

| Contract | Constant | Value |
|---|---|---|
| escrow | `GRACE_PERIOD` | 14 days (`14 * 24 * 60 * 60` s) |
| escrow | `MAX_DEADLINE_EXTENSION` | 365 days (`365 * 24 * 60 * 60` s) past the current ledger time |
| milestones | `GRACE_PERIOD` | 14 days (`14 * 24 * 60 * 60` s) |
| maintenance-pool | `INACTIVITY_WINDOW` | 90 days (`90 * 24 * 60 * 60` s) |
| maintenance-pool | `MAX_DEPOSITS` | 50 deposits per pool |

**Escrow — `refund(issue_id)`**

- Before `deadline + GRACE_PERIOD`: admin-only (`require_auth` on the
  stored admin).
- At or after `deadline + GRACE_PERIOD`: callable by anyone, no auth.
- Every contributor gets back exactly their own contributed amount.
- Rejected once the escrow is `Paid` (`AlreadyPaid`) or `Refunded`
  (`AlreadyRefunded`). Not blocked by `pause`.
- `extend_deadline` moves `deadline` later, which pushes the
  permissionless window back by the same amount.

**Milestones — `cancel_milestone` / `cancel_milestone_after_deadline`**

- `cancel_milestone`: admin-only, any time.
- `cancel_milestone_after_deadline`: callable by anyone, no auth, but only
  at or after `deadline + GRACE_PERIOD` (`DeadlineNotPassed` before
  that). `create_milestone` rejects a `deadline` that is not in the
  future, so this path can never be open from the start.
- Both refund only `remaining_budget` (never-allocated funds), split
  across contributors in proportion to what each put in, then close the
  milestone. Funds still reserved by `allocate` for an unreleased issue
  are *not* refunded — the admin must `deallocate` them first.
- Rejected once the milestone is closed (`MilestoneClosed`). Not blocked
  by `pause`.

**Maintenance pool — `reclaim_deposit(pool_id, deposit_index, sponsor)`**

- No admin path; each deposit is reclaimed individually by its original
  sponsor (`sponsor.require_auth()`, `NotDepositSponsor` otherwise).
- Allowed only once `now >= last_activity + INACTIVITY_WINDOW`, where
  `last_activity = max(pool.last_withdraw_at, pool.created_at,
  deposit.timestamp)` (`InactivityWindowNotElapsed` before that). Every
  oracle `withdraw` sets `last_withdraw_at` and so restarts the window
  for all deposits in the pool; a reclaim does not.
- Returns the deposit's pro-rata share of the current pool balance:
  `pool.balance * deposit.amount / total_unreclaimed_deposits`. This prevents
  an early claimant from taking another sponsor's share after shared
  withdrawals. A reclaim can return less than the original deposit, and a
  share that rounds to zero fails with `InsufficientBalance` without consuming
  the claim. A deposit can be reclaimed only once (`AlreadyReclaimed`). Not
  blocked by `pause`.
- A pool holds at most `MAX_DEPOSITS` deposits (`TooManyDeposits` after
  that), which bounds the number of separately reclaimable records.

## Data models

```rust
// escrow
pub enum EscrowStatus { Funded, Paid, Refunded }
pub struct Escrow {
    pub token: Address,
    pub amount: i128, // sum of every contribution accepted so far
    pub status: EscrowStatus,
    pub created_at: u64,
    pub deadline: u64,
    pub contributor_count: u32, // enumerate via get_contribution(0..contributor_count)
}
pub struct Contribution {
    pub sponsor: Address,
    pub amount: i128,
}

// milestones
pub struct Milestone {
    pub sponsor: Address, // original funder; always contribution index 0
    pub token: Address,
    pub total_budget: i128, // sum of every contribution accepted so far
    pub remaining_budget: i128, // unallocated remainder, refunded on cancel
    pub created_at: u64,
    pub closed: bool,
    pub allocations: Map<u64, i128>, // issue_id -> allocated amount
    pub contributor_count: u32, // enumerate via get_contribution(0..contributor_count)
}
pub struct Contribution {
    pub sponsor: Address,
    pub amount: i128,
}
pub enum IssueStatus { Allocated, Released }

// maintenance-pool
pub struct MaintenancePool {
    pub token: Address,
    pub balance: i128,
    pub total_deposited: i128,
    pub total_withdrawn: i128,
    pub created_at: u64,
    pub deposit_count: u32, // capped at MAX_DEPOSITS (50); further deposits rejected with DepositCountOverflow
}
pub struct Deposit {
    pub sponsor: Address,
    pub amount: i128,
    pub timestamp: u64,
}
```

Each contract's config (`Admin`, `Treasury`, `FeeBps`) lives in **instance
storage** (small, always loaded with the contract). Per-issue/milestone/pool
records live in **persistent storage** keyed by an enum (`DataKey`) so they
survive independently and can be individually TTL-extended. The `deposit_count`
in `MaintenancePool` is capped at `MAX_DEPOSITS` (50) to bound the cost of
per-deposit iteration loops; further deposits are rejected with a typed
`DepositCountOverflow` error.

### Storage & TTL

Most persistent writes (`fund`, `contribute`, `release`, `refund`, and the
equivalent calls in `milestones`/`maintenance-pool`) re-bump TTL with a flat
`extend_ttl(..., 100_000, 500_000)` — about **~29 days** of real time at
Stellar's ~5-second ledger close (`500_000 × 5 ÷ 86,400`), tuned for a
multi-month bounty/release lifecycle and re-applied on essentially every
interaction, so an active record's TTL keeps being pushed out in practice.

`escrow::extend_deadline` is the one place that flat bump used to create a
real gap: it lets a contributor push `deadline` arbitrarily far into the
future, but the flat ~29-day TTL bump didn't scale with it — a
`new_deadline` a year out bought no more actual on-chain survivability than
one a week out, silently, with nothing in the interface warning that the
two aren't related (MergeFi/contracts#56). `extend_deadline` (and the
permissionless `keep_alive`) now scale the TTL bump toward the target
deadline instead, capped at Soroban's own real ceiling on how far a single
call can extend a persistent entry (`env.ledger().max_live_until_ledger()`,
roughly a year on a typically-configured network — a genuine protocol
limit, not a number this codebase chose).

**What this does *not* guarantee:** a `new_deadline` set further out than
that ceiling still only receives the maximum extension a single call can
grant — the record is not guaranteed to survive all the way to a
multi-year deadline from one `extend_deadline` call. For that, call
`keep_alive` again periodically (well within the ceiling's own window) —
the sponsor, any contributor, or an automated `mergefi-backend` job can do
this; it needs no authorization since it can only ever keep a record alive
longer, never change what it holds or who it pays. If a record's TTL does
lapse anyway (no one called anything on it for the full ~29-day-to-~1-year
window, depending which bump last applied), it moves toward archival and,
once archived, becomes fully inaccessible — unreadable via `get_escrow`,
unreleasable, unrefundable — until someone submits a `RestoreFootprint`
operation. Restoring an archived entry is a real Soroban operation but is
not automated by anything in this repo's scripts today.

## Contract events

The milestones and maintenance-pool contracts publish typed Soroban events
for successful funding, allocation, payout, refund, recovery, and
administrative operations. Milestone events index `milestone_id` and, where
applicable, `issue_id`; maintenance-pool events index `pool_id`. Releases and
withdrawals publish a summary containing the fee and treasury, plus one
recipient event for each positive payout. Milestone cancellations and
maintenance-pool reclaims likewise publish recipient-level refund events.
Clients should consume these events for an auditable transaction history
rather than infer transfers from state snapshots alone.

## Security model

- **Admin / oracle authorization.** Two `Address` values are set at
  `initialize`: `admin` for high-trust operations and `oracle` for
  routine backend payouts. Calls that assert "the reported off-chain event
  actually happened" (`release`, `release_issue`, `withdraw`) require
  `oracle.require_auth()`. Administrative operations (`pause`, `unpause`,
  `upgrade`, role rotation, treasury rotation, and early emergency paths)
  require `admin.require_auth()`. Soroban's `require_auth` means the
  relevant signing key must actually authorize that specific invocation —
  there's no way to spoof it by simply calling the contract from an
  arbitrary account.
- **Sponsor authorization.** `fund`, `create_milestone`, and `deposit`
  require the sponsor's own `require_auth()` — a backend key can never
  move a sponsor's funds *into* escrow on their behalf without their
  signature (only *out*, once deposited, per the payout rules above).
- **No re-initialization.** `initialize` checks `storage().instance().has(&DataKey::Admin)`
  and rejects with `AlreadyInitialized` if already set, so admin/oracle/treasury/fee
  can't be silently swapped out post-deployment by calling `initialize` again.
- **`initialize` requires the named admin and oracle authorization.** All
  three contracts' `initialize` calls `admin.require_auth()` and
  `oracle.require_auth()`, so nobody can name a third-party address for
  either role without that address's consent. This is a narrower guarantee
  than it might sound like — it
  does **not** prevent an attacker from front-running the legitimate
  deployer's `initialize` call by naming *themselves* as admin/oracle instead,
  since they can trivially authorize their own address. See
  `docs/access-control-audit.md` for the full analysis and why closing
  that race requires a structural change (an atomic deploy+init
  constructor) rather than an in-contract check.
- **Fee mechanics.** `fee_bps` is basis points (1/100 of a percent) out of
  10000, validated `<= 10000` at `initialize`. It's deducted from the top
  of every payout (`release`, `release_issue`, `withdraw`) before the
  remainder is split among recipients — the treasury is paid in the same
  transaction as the recipients, so there's no separate "sweep fees"
  step that could be skipped.
- **Replay / double-spend protection.** Every escrow/milestone-issue
  carries an explicit status (`Funded → Paid | Refunded`, or
  `Allocated → Released`). `release`/`release_issue`/`refund` all check
  this status first and reject (`AlreadyPaid`, `AlreadyRefunded`,
  `IssueAlreadyReleased`) rather than trusting the caller not to invoke
  twice — this is what makes it safe for the backend to retry a
  failed/uncertain call.
- **Deadline handling.** `deadline` is a ledger timestamp (`env.ledger().timestamp()`,
  Unix seconds) set by the sponsor at `fund` time. Before the deadline,
  only the admin can force a refund (e.g. issue explicitly cancelled).
  After the deadline, *anyone* can call `refund` — it always pays out to
  the original sponsor address stored in the record, never the caller, so
  permissionless-after-expiry doesn't create a theft vector; it just
  removes the backend as a liveness dependency for getting stuck funds
  back. The sponsor can call `extend_deadline` at any point before the
  escrow is paid or refunded to push their own deadline later (never
  earlier) if they want more time — see
  `docs/refund-permissionless-analysis.md`.
- **Split validation.** Basis points across all recipients in a `release`
  call must sum to exactly `10_000`; anything else is rejected
  (`InvalidSplit`) before any tokens move. An empty recipients vector is
  also rejected rather than silently paying no one.
- **Atomic payout revert risk.** In `release` (escrow) and `release_issue`
  (milestones), payouts are executed atomically in a single loop over all
  recipients. If even a single recipient address does not have a valid
  trustline or has a frozen account (unauthorized trustline) for the target
  asset, their token transfer will fail/panic, reverting the *entire* payout
  and blocking all other recipients. To mitigate this risk, `mergefi-backend`
  **must** validate that all recipient accounts have active, authorized
  trustlines for the asset before sending the `release`/`release_issue`
  transaction on-chain. If any recipient is blocked, the backend should
  hold back their share or request the project admin to adjust the split
  to avoid blocking the transaction.
- **Token transfers** go through the standard Soroban token interface
  (`soroban_sdk::token::Client`, compatible with the Stellar Asset
  Contract and any SEP-41-compliant custom token), so these contracts
  work with any asset issued on Stellar, not just XLM.

## Backend integration (`mergefi-backend`)

`mergefi-backend` is expected to hold the routine `oracle` keypair for
each deployed contract (escrow, milestones, maintenance-pool — these can
share one oracle key or use separate ones per environment) and drive them
over Soroban RPC using `stellar-sdk` / `soroban-client` (or the Rust
`soroban-cli`/`soroban_rpc` client, if the backend is Rust). Typical
integration points:

1. **On issue funded (Stellar payment observed / sponsor UI flow):**
   nothing to do here — `fund`/`create_milestone`/`deposit` are called
   directly by the sponsor's wallet, not by the backend. The backend
   tracks funding status by polling the `get_escrow` / `get_milestone` /
   `get_pool` view functions (free simulated calls — no signing or fee
   required) and/or by streaming contract events from a Soroban RPC event
   subscription. Escrow emits `EscrowFunded`, `EscrowContributed`,
   `EscrowReleased` and `EscrowPaidTo`, `EscrowRefunded` and
   `EscrowRefundPaid`, and `EscrowDeadlineExtended`; all escrow lifecycle
   events include `issue_id` as an indexed topic. Administrative changes
   (initialization, pause state, admin/oracle/treasury/fee changes, and
   upgrades) are also emitted. The view-function path is authoritative
   — events are best-effort delivery and may be pruned by the RPC node.
2. **On PR merged (GitHub webhook):** backend resolves which
   `issue_id`/`milestone_id` the merged PR is tied to, resolves the
   contributor(s) and their split (single payee, or a team split it
   computed from co-author metadata / maintainer input), builds a
   `release` / `release_issue` invocation, signs it with the oracle key,
   and submits it via Soroban RPC (`simulateTransaction` →
   `sendTransaction`). It should treat the call as idempotent — the
   contract itself rejects double-release, so a retry after a network
   timeout is safe to just re-send.
3. **On issue closed without merge / deadline passed:** backend calls
   `refund` (admin path) or lets it sit — since refund is permissionless
   after `deadline`, the backend doesn't strictly need to call it at all
   once expired, though it likely does for UX (so sponsors don't have to
   trigger it manually).
4. **Maintenance draw-downs:** backend authorizes `withdraw` against a
   pool when it determines (via its own off-chain rules — e.g. a
   maintainer's recurring stipend, or a one-off review-load payout) that
   a maintainer should be paid from the standing pool.
5. **Reading state:** all `get_*` view functions are free simulated calls
   (no signature/fee) and are the primary way the backend/API layer keeps
   its own database in sync with on-chain truth after any write.

High-trust operations use the separate `admin` key: `pause`, `unpause`,
`upgrade`, `set_admin`, `set_oracle`, treasury rotation, and recovery
flows. The admin key should be kept colder than the backend oracle key,
or represented by a Stellar multisig / governance-controlled address.

## Build, test, deploy

### Prerequisites

- Rust 1.95.0 (the version pinned in `rust-toolchain.toml` and used by CI).
- The `wasm32v1-none` target for building deployable contract wasm:
  `rustup target add wasm32v1-none`.
  (Soroban's host requires this target rather than the legacy
  `wasm32-unknown-unknown`.)
- [`stellar-cli`](https://developers.stellar.org/docs/tools/cli/install-cli)
  (the successor to `soroban-cli`) for `contract deploy` /
  `contract invoke` against testnet/mainnet. **Not installed in the
  environment this repo was built in** — deploy steps below are
  documented but untested-in-this-session; contract compilation and all
  unit tests were verified without it.

### Commands

```sh
make build        # cargo build --target wasm32v1-none --release, all 3 contracts
make build-logs   # cargo build --target wasm32v1-none --profile release-with-logs (release opt + debug assertions/logs)
make test         # cargo test --workspace (native target, no wasm needed)
make deploy       # example stellar contract deploy calls, see Makefile
```

### Documentation enforcement

All four crates (`mergefi-common`, `mergefi-escrow`, `mergefi-milestones`,
`mergefi-maintenance-pool`) enforce `#![warn(missing_docs)]` — every public
item must have a doc comment. CI runs `cargo doc --workspace --no-deps
--document-private-items` with `RUSTDOCFLAGS="-D warnings"`, so any new
`pub fn`, `pub struct`, `pub const`, or `pub trait` without a `///` comment
will fail the build.

Or directly:

```sh
cargo test --workspace
cargo build --target wasm32v1-none --release \
  -p mergefi-escrow -p mergefi-milestones -p mergefi-maintenance-pool
# For debugging issues that only reproduce under release optimizations:
cargo build --target wasm32v1-none --profile release-with-logs \
  -p mergefi-escrow -p mergefi-milestones -p mergefi-maintenance-pool
```

Verified: `cargo test --workspace` — **all tests pass** (the exact count
grows as tests are added, so it is not tracked here; coverage includes the
access-control boundary matrix, pause/oracle checks, and the multi-sponsor
crowdfunding tests) on the native target using
`soroban_sdk::testutils` (`Env::default()`, `Address::generate`,
`mock_all_auths`, `register_stellar_asset_contract_v2` for a test token).

> **Note on `cargo test --release` (issue #143):** the tests above run
> under the default `dev`/`test` profile, not `release`. `Cargo.toml`'s
> `[profile.release]` sets `panic = "abort"` (standard for minimizing WASM
> binary size, alongside `opt-level = "z"` / `strip = "symbols"`), which is
> fundamentally incompatible with Rust's built-in test harness — the
> harness needs unwinding to catch `#[should_panic]` tests and keep running
> the remaining tests after a panic, which `panic = "abort"` doesn't allow.
> `cargo test --release` against this workspace will fail to build for that
> reason; this isn't a bug to fix here, it's an inherent tension between
> `panic = "abort"` and `libtest`. Concretely, this means the tests
> covering `.unwrap()`-driven panic paths (e.g. an archived-storage-entry
> panic risk in `refund`/`extend_deadline`) are exercised under the `dev`
> profile's unwind-on-panic behavior, not the abort-on-trap behavior the
> deployed `.wasm` actually has — that behavioral difference is inferred
> from the Soroban host's documented WASM-trap handling, not verified by
> `cargo test` directly.
The `wasm32v1-none` release build was also verified — all three contracts
compile to `.wasm` in `target/wasm32v1-none/release/`.

### Deployed on Stellar testnet

> [!WARNING]
> **This deployment is stale.** The contract IDs below were deployed on
> 2026-07-05 and have not been redeployed since. The WASM live at those
> addresses predates every contract change listed under
> [what the deployed WASM predates](#what-the-deployed-wasm-predates),
> including three access-control fixes. Testing against these IDs
> exercises the July code, not `main`. Redeploy before relying on them.

All three contracts were deployed and initialized on testnet on
2026-07-05. `stellar-cli`'s HTTP client couldn't reach the RPC endpoint from
the environment this was deployed from (a local TLS/cert issue, not a
Stellar-side problem), so `scripts/deploy.mjs` and `scripts/invoke.mjs`
(thin wrappers around `@stellar/stellar-sdk`) were used instead to
perform the same upload → create-contract → initialize flow the CLI
would otherwise do.
For payout methods such as `release` and `release_issue`, `invoke.mjs`
accepts recipient splits as `recipients:<address>=<bps>,<address>=<bps>`
(for example, `recipients:G...=7000,G...=3000`).

| Contract | Contract ID | Stellar Expert |
|---|---|---|
| `mergefi-escrow` | `CAY77D2SFDVQYONSPYHOEWARE3UIWQDYHWWI2WXNPFBLBKR2Q4GEWXFB` | [View on Stellar Expert](https://stellar.expert/explorer/testnet/contract/CAY77D2SFDVQYONSPYHOEWARE3UIWQDYHWWI2WXNPFBLBKR2Q4GEWXFB) |
| `mergefi-milestones` | `CBBRLSL6TM6XCNP2XBVT4GFHJ3NNPFKI2BCZQJ4U3TI7GV7DO2F2HG6F` | [View on Stellar Expert](https://stellar.expert/explorer/testnet/contract/CBBRLSL6TM6XCNP2XBVT4GFHJ3NNPFKI2BCZQJ4U3TI7GV7DO2F2HG6F) |
| `mergefi-maintenance-pool` | `CD46U7WTEM2I77TXQI2VIBRQXOHEFEYYR2XFA7OVGTXX5M2F7Z3ZQOX2` | [View on Stellar Expert](https://stellar.expert/explorer/testnet/contract/CD46U7WTEM2I77TXQI2VIBRQXOHEFEYYR2XFA7OVGTXX5M2F7Z3ZQOX2) |

All three legacy testnet contracts were initialized with the same admin/treasury address
(`GBUXADZJ7O4NM7S7CDZYVXGP37M772D2TYMFBT2QFH2JSRCFEJPAVW5N`, a
throwaway testnet-only account) and a 250 bps (2.5%) treasury fee. They
do not contain the upgrade/pause/oracle features described above; deploy
fresh testnet contracts from this branch before treating those features as
available.
View them on Stellar Expert:
- [`mergefi-escrow`](https://stellar.expert/explorer/testnet/contract/CAY77D2SFDVQYONSPYHOEWARE3UIWQDYHWWI2WXNPFBLBKR2Q4GEWXFB)
- [`mergefi-milestones`](https://stellar.expert/explorer/testnet/contract/CBBRLSL6TM6XCNP2XBVT4GFHJ3NNPFKI2BCZQJ4U3TI7GV7DO2F2HG6F)
- [`mergefi-maintenance-pool`](https://stellar.expert/explorer/testnet/contract/CD46U7WTEM2I77TXQI2VIBRQXOHEFEYYR2XFA7OVGTXX5M2F7Z3ZQOX2)

#### What the deployed WASM predates

Roughly three dozen commits have landed against `contracts/` since that
deploy. The behaviour-changing ones, grouped:

**Access control** — the deployed `initialize` performs no
`require_auth()` at all, so on those contract IDs anyone can name a
third-party address as admin on the first call:

- `initialize` now requires admin auth in all three contracts (#30).
  This is a partial mitigation only; #33 tracks the structural fix for
  initializer front-running.

**Fund flow**

- Escrow and milestones both support multi-sponsor crowdfunding; the
  deployed versions allow exactly one sponsor per `issue_id` (#57, #58).
- `refund` iterates a contribution ledger rather than a single sponsor
  field, and the refund/release race at the deadline is resolved.
- `extend_deadline` exists at all, and is callable by any contributor.

**Split math**

- Dust distribution is O(n log n) rather than O(n²) (#55), which matters
  because recipient count is unbounded (#8).
- The adversarial-ordering exploit in `compute_split` is fixed by a
  deterministic tie-breaker (#25). On the deployed WASM an attacker who
  controls their index absorbs up to `recipients.len() - 1` minor units
  of dust per call.

**TTL**

- `extend_deadline` scales the persistent-entry TTL bump to
  `new_deadline` instead of a fixed ~29 days, and a permissionless
  `keep_alive` was added (#56). On the deployed WASM a far-future
  `new_deadline` returns success while the entry can still expire long
  before it.

To redeploy (e.g. after a contract change), once `stellar-cli` has
working network access:

```sh
stellar keys generate mergefi-admin --network testnet --fund
make deploy-escrow NETWORK=testnet SOURCE_ACCOUNT=mergefi-admin \
  ADMIN=<ADMIN_G...> ORACLE=<ORACLE_G...> TREASURY=<TREASURY_G...> FEE_BPS=250
```

The deploy targets invoke `initialize` after creating the contract and stop
with an error if initialization fails. Initialization arguments are required
because the contracts have different optional parameters; the targets use
`None` for optional sponsor caps and recovery addresses. This is two
transactions, so production deployments should also verify the resulting
contract's admin immediately after deployment.

```sh
make deploy-escrow NETWORK=testnet SOURCE_ACCOUNT=mergefi-admin \
  ADMIN=<ADMIN_G...> ORACLE=<ORACLE_G...> TREASURY=<TREASURY_G...> FEE_BPS=250
```

### Generated TypeScript bindings

Run `make bindings` to build the three optimized WASM contracts and generate
the TypeScript clients under `bindings/`. The CI workflow uploads
`typescript-contract-bindings-<commit-sha>` for every build and attaches
`typescript-contract-bindings.tar.gz` to published GitHub releases. Backend
consumers can download that artifact from the corresponding workflow run or
release; it contains a separate generated npm package for each contract.

Both scripts default to Stellar testnet but can be pointed at other networks
via environment variables:
Pass signing keys through `DEPLOYER_SECRET` or `INVOKER_SECRET` environment
variables; deploy and invoke do not accept secret keys as positional arguments.

```sh
RPC_URL=https://soroban-mainnet.stellar.org \
NETWORK_PASSPHRASE=Public Global Stellar Network ; September 2015 \
DEPLOYER_SECRET=<SECRET_KEY> \
  node scripts/deploy.mjs target/wasm32v1-none/release/mergefi_escrow.wasm escrow
```

### Full integration flow example

The commands above show single, isolated `deploy.mjs`/`invoke.mjs` calls.
For a complete, runnable reference chaining several calls into an actual
integration flow (`initialize` → `deposit` → `withdraw` against
`mergefi-maintenance-pool`), see
[`scripts/examples/deposit-withdraw-flow.sh`](scripts/examples/deposit-withdraw-flow.sh):

```sh
ADMIN_SECRET=<SECRET_KEY> \
TOKEN=<SAC_CONTRACT_ID> \
  ./scripts/examples/deposit-withdraw-flow.sh
```

## Upgrading and Emergency Operations

All three contracts now initialize with a separate high-trust `admin` and
routine `oracle` address. The oracle signs frequent backend payout calls
(`release`, `release_issue`, `withdraw`); the admin signs rare operational
actions (`pause`, `unpause`, `upgrade`, and key rotation).

`upgrade(new_wasm_hash)` is admin-gated and calls Soroban's
`env.deployer().update_current_contract_wasm(...)`, preserving the current
contract address and existing storage. It does not change
`DataKey::Version`: after installing the new WASM, call the new code's
admin-only `migrate(from_version)` entrypoint. The migration rejects an
unexpected source version and is safe to retry. `get_version()` reports the
stored schema version; this release migrates existing version-1 instances
to version 2.

During an incident, admin can call `pause()` to block new deposits/funding
and oracle-controlled payout paths while leaving refund/recovery-style
paths available where the contract supports them. See:

- `docs/upgrade-storage-migration-design.md`
- `docs/pause-circuit-breaker-design.md`
- `docs/two-key-admin-oracle-design.md`
- `docs/maintenance-pool-pagination-analysis.md`

## Roadmap

- Extract shared split/fee math (`compute_split`) into a common
  non-contract Rust crate to remove the duplication between
  `mergefi-escrow` and `mergefi-milestones` noted above.
- Consider a timelock or multisig-admin wrapper for high-trust operations
  after the two-key contract-level admin/oracle split has been audited.
- Support partial milestone/pool refunds and issue re-allocation
  (currently `allocate` is one-shot per issue).
- Add integration tests against `stellar-cli`'s local sandbox network
  once available, to validate actual RPC-level invocation from a
  `mergefi-backend`-shaped client rather than only `testutils`.
- Revisit the accepted cross-contract double-funding gap (see "Why three
  contracts instead of one" → "Cross-contract double-funding") if backend-
  layer mitigation ever proves insufficient in practice — the shared
  on-chain registry contract considered and rejected there remains the
  fallback if a stronger, on-chain guarantee becomes worth the coupling
  cost.

### Operational guardrails and backend responsibilities

This repo intentionally keeps the contracts narrow and focused on on-chain
money movement. The contracts do not attempt to reconcile GitHub state,
prevent duplicate issue commitments across product surfaces, or verify a
recipient can receive the token before a payout is submitted.

That means the backend and surrounding operator tooling remain the first line
of defense for workflow integrity:

- `mergefi-backend` should treat a GitHub issue as committed once, even if
  the same underlying work might later be routed through multiple entrypoints;
- any payout path that depends on an external recipient being able to receive
  the token should be preflight-checked before submitting the transaction;
- contract-level invariants are the minimum guarantee, not a substitute for the
  backend's own bookkeeping and validation.

This keeps the contract surface easier to reason about while making the
backend's role explicit: it remains the system of record for issue lifecycle
and the clearest place to catch accidental double-commitment or invalid
recipient conditions before they hit the chain.

## Recent Changes
- See [CHANGELOG.md](CHANGELOG.md) for notable behavior changes and release history.
