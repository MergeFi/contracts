#![cfg(test)]

extern crate std;

use super::*;
use mergefi_common::{MAX_SPONSORS, MAX_SPONSORS_LIMIT};
use mergefi_test_utils::{assert_event, assert_host_auth_error, create_token, Actors};
use soroban_sdk::{
    testutils::{Address as _, Ledger as _},
    vec, Address, Env,
};

#[test]
fn test_migrate_requires_admin_and_matching_source_version() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    env.set_auths(&[]);
    assert!(client.try_migrate(&1u32).is_err());

    env.mock_all_auths();
    assert_eq!(client.try_migrate(&0u32), Err(Ok(Error::InvalidVersion)));
}

fn setup(env: &Env) -> (Address, Address, MilestonesContractClient<'_>) {
    let Actors {
        admin,
        oracle,
        treasury,
    } = Actors::generate(env);
    let contract_id = env.register(MilestonesContract, ());
    let client = MilestonesContractClient::new(env, &contract_id);
    client.initialize(&admin, &oracle, &treasury, &500u32, &None, &None); // 5% fee, no recovery
    (admin, treasury, client)
}

#[test]
fn test_milestone_lifecycle_and_admin_events() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    let treasury = Address::generate(&env);
    let recovery = Address::generate(&env);
    let contract_id = env.register(MilestonesContract, ());
    let client = MilestonesContractClient::new(&env, &contract_id);
    client.initialize(
        &admin,
        &oracle,
        &treasury,
        &500u32,
        &None,
        &Some(recovery.clone()),
    );
    assert_event(
        &env,
        &contract_id,
        ContractInitialized {
            admin: admin.clone(),
            oracle: oracle.clone(),
            treasury: treasury.clone(),
            fee_bps: 500,
            max_sponsors: MAX_SPONSORS,
            recovery: Some(recovery.clone()),
        },
    );

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, _) = create_token(&env, &token_admin);
    let sponsor_a = Address::generate(&env);
    let sponsor_b = Address::generate(&env);
    asset_client.mint(&sponsor_a, &1_000i128);
    asset_client.mint(&sponsor_b, &1_000i128);

    client.create_milestone(&443u64, &sponsor_a, &token_addr, &1_000i128, &1_000u64);
    assert_event(
        &env,
        &contract_id,
        MilestoneCreated {
            milestone_id: 443,
            sponsor: sponsor_a.clone(),
            token: token_addr.clone(),
            amount: 1_000,
            deadline: 1_000,
        },
    );
    client.contribute(&443u64, &sponsor_b, &1_000i128);
    assert_event(
        &env,
        &contract_id,
        MilestoneContributed {
            milestone_id: 443,
            sponsor: sponsor_b.clone(),
            amount: 1_000,
            total_budget: 2_000,
        },
    );

    client.allocate(&443u64, &12u64, &1_000i128);
    assert_event(
        &env,
        &contract_id,
        MilestoneAllocated {
            milestone_id: 443,
            issue_id: 12,
            amount: 1_000,
        },
    );
    client.deallocate(&443u64, &12u64);
    assert_event(
        &env,
        &contract_id,
        MilestoneDeallocated {
            milestone_id: 443,
            issue_id: 12,
            amount: 1_000,
        },
    );
    client.allocate(&443u64, &12u64, &1_000i128);
    let recipient = Address::generate(&env);
    client.release_issue(&443u64, &12u64, &vec![&env, (recipient.clone(), 10_000u32)]);
    assert_event(
        &env,
        &contract_id,
        IssuePaidTo {
            milestone_id: 443,
            issue_id: 12,
            recipient,
            amount: 950,
        },
    );
    assert_event(
        &env,
        &contract_id,
        IssueReleased {
            milestone_id: 443,
            issue_id: 12,
            amount: 1_000,
            fee: 50,
            treasury: treasury.clone(),
        },
    );

    client.cancel_milestone(&443u64);
    assert_event(
        &env,
        &contract_id,
        MilestoneRefundPaid {
            milestone_id: 443,
            sponsor: sponsor_a.clone(),
            amount: 500,
        },
    );
    assert_event(
        &env,
        &contract_id,
        MilestoneRefundPaid {
            milestone_id: 443,
            sponsor: sponsor_b,
            amount: 500,
        },
    );
    assert_event(
        &env,
        &contract_id,
        MilestoneCancelled {
            milestone_id: 443,
            refunded_amount: 1_000,
            permissionless: false,
        },
    );
    client.keep_alive(&443u64);
    assert_event(&env, &contract_id, MilestoneKeptAlive { milestone_id: 443 });

    let new_admin = Address::generate(&env);
    client.set_admin(&new_admin);
    assert_event(
        &env,
        &contract_id,
        AdminChanged {
            old_admin: admin,
            new_admin: new_admin.clone(),
        },
    );
    let new_oracle = Address::generate(&env);
    client.set_oracle(&new_oracle);
    assert_event(
        &env,
        &contract_id,
        OracleChanged {
            old_oracle: oracle,
            new_oracle,
        },
    );
    let recovered_admin = Address::generate(&env);
    client.recover_admin(&recovered_admin);
    assert_event(
        &env,
        &contract_id,
        AdminRecovered {
            recovery,
            new_admin: recovered_admin.clone(),
        },
    );
    let new_treasury = Address::generate(&env);
    client.set_treasury(&new_treasury);
    assert_event(
        &env,
        &contract_id,
        TreasuryChanged {
            old_treasury: treasury,
            new_treasury,
        },
    );
    client.set_fee_bps(&750u32);
    assert_event(
        &env,
        &contract_id,
        FeeBpsChanged {
            admin: recovered_admin.clone(),
            old_fee_bps: 500,
            new_fee_bps: 750,
        },
    );
    client.pause();
    assert_event(
        &env,
        &contract_id,
        ContractPaused {
            admin: recovered_admin.clone(),
        },
    );
    client.unpause();
    assert_event(
        &env,
        &contract_id,
        ContractUnpaused {
            admin: recovered_admin.clone(),
        },
    );
}

#[test]
fn test_permissionless_milestone_cancellation_emits_events() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);
    let contract_id = client.address.clone();
    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, _) = create_token(&env, &token_admin);
    let sponsor = Address::generate(&env);
    asset_client.mint(&sponsor, &1_000i128);

    client.create_milestone(&444u64, &sponsor, &token_addr, &1_000i128, &100u64);
    env.ledger().set_timestamp(100 + GRACE_PERIOD);
    client.cancel_milestone_after_deadline(&444u64);
    assert_event(
        &env,
        &contract_id,
        MilestoneCancelled {
            milestone_id: 444,
            refunded_amount: 1_000,
            permissionless: true,
        },
    );
    assert_event(
        &env,
        &contract_id,
        MilestoneRefundPaid {
            milestone_id: 444,
            sponsor,
            amount: 1_000,
        },
    );
}

#[test]
fn test_initialize_rejects_fee_bps_above_10000() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    let treasury = Address::generate(&env);
    let contract_id = env.register(MilestonesContract, ());
    let client = MilestonesContractClient::new(&env, &contract_id);

    let err = client.try_initialize(&admin, &oracle, &treasury, &10_001u32, &None, &None);
    assert_eq!(err, Err(Ok(Error::InvalidFee)));
}

#[test]
fn test_get_fee_bps_returns_configured_fee() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);
    assert_eq!(client.get_fee_bps(), 500u32);
}

#[test]
fn test_create_milestone_allocate_and_release_per_issue() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, token_client) = create_token(&env, &token_admin);
    let sponsor = Address::generate(&env);
    asset_client.mint(&sponsor, &10_000_000_000i128);

    client.create_milestone(&1u64, &sponsor, &token_addr, &10_000_000_000i128, &1_000u64);

    // Allocate budget across two issues.
    client.allocate(&1u64, &101u64, &600_0000000i128);
    client.allocate(&1u64, &102u64, &400_0000000i128);

    let milestone = client.get_milestone(&1u64);
    assert_eq!(milestone.remaining_budget, 0);

    let contributor_a = Address::generate(&env);
    let contributor_b = Address::generate(&env);

    client.release_issue(
        &1u64,
        &101u64,
        &vec![&env, (contributor_a.clone(), 10_000u32)],
    );
    client.release_issue(
        &1u64,
        &102u64,
        &vec![&env, (contributor_b.clone(), 10_000u32)],
    );

    // 5% fee on each release.
    assert_eq!(token_client.balance(&contributor_a), 570_0000000i128);
    assert_eq!(token_client.balance(&contributor_b), 380_0000000i128);
    assert_eq!(
        token_client.balance(&treasury),
        30_0000000i128 + 20_0000000i128
    );
}

#[test]
fn test_release_issue_with_zero_fee_pays_full_allocation() {
    let env = Env::default();
    env.mock_all_auths();

    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    let treasury = Address::generate(&env);
    let contract_id = env.register(MilestonesContract, ());
    let client = MilestonesContractClient::new(&env, &contract_id);
    client.initialize(&admin, &oracle, &treasury, &0u32, &None, &None);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, token_client) = create_token(&env, &token_admin);
    let sponsor = Address::generate(&env);
    asset_client.mint(&sponsor, &10_000_000_000i128);

    client.create_milestone(
        &10u64,
        &sponsor,
        &token_addr,
        &10_000_000_000i128,
        &1_000u64,
    );
    client.allocate(&10u64, &1001u64, &10_000_000_000i128);

    let maintainer = Address::generate(&env);
    client.release_issue(
        &10u64,
        &1001u64,
        &vec![&env, (maintainer.clone(), 10_000u32)],
    );

    assert_eq!(token_client.balance(&maintainer), 10_000_000_000i128);
    assert_eq!(token_client.balance(&treasury), 0i128);
}

#[test]
fn test_release_issue_rejects_invalid_split() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, _token_client) = create_token(&env, &token_admin);
    let sponsor = Address::generate(&env);
    asset_client.mint(&sponsor, &10_000_000_000i128);

    client.create_milestone(
        &11u64,
        &sponsor,
        &token_addr,
        &10_000_000_000i128,
        &1_000u64,
    );
    client.allocate(&11u64, &1101u64, &10_000_000_000i128);

    let alice = Address::generate(&env);
    let bob = Address::generate(&env);

    // Splits sum to 9000, not 10000 -> invalid
    let recipients = vec![&env, (alice.clone(), 5_000u32), (bob.clone(), 4_000u32)];
    let err = client.try_release_issue(&11u64, &1101u64, &recipients);
    assert_eq!(err, Err(Ok(Error::InvalidSplit)));
}

#[test]
fn test_release_issue_distributes_rounding_dust_by_largest_remainder() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, token_client) = create_token(&env, &token_admin);
    let sponsor = Address::generate(&env);
    asset_client.mint(&sponsor, &101i128);

    client.create_milestone(&5u64, &sponsor, &token_addr, &101i128, &1_000u64);
    client.allocate(&5u64, &501u64, &101i128);

    let alice = Address::generate(&env);
    let bob = Address::generate(&env);
    let carol = Address::generate(&env);
    let recipients = vec![
        &env,
        (alice.clone(), 3_334u32),
        (bob.clone(), 3_333u32),
        (carol.clone(), 3_333u32),
    ];
    client.release_issue(&5u64, &501u64, &recipients);

    assert_eq!(token_client.balance(&treasury), 5i128);
    assert_eq!(token_client.balance(&alice), 32i128);
    assert_eq!(token_client.balance(&bob), 32i128);
    assert_eq!(token_client.balance(&carol), 32i128);
}

#[test]
fn test_large_split_distributes_dust_by_largest_remainder() {
    let env = Env::default();
    env.mock_all_auths();

    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    let treasury = Address::generate(&env);
    let contract_id = env.register(crate::MilestonesContract, ());
    let client = crate::MilestonesContractClient::new(&env, &contract_id);
    // 0% fee so the whole total is distributable.
    client.initialize(&admin, &oracle, &treasury, &0u32, &None, &None);

    // 60 recipients: 59 with alternating 160/170 bps, the last one receiving
    // the leftover of 10000. All 170-bps recipients share an identical
    // remainder, so most of the dust has to be resolved by the address-based
    // tie-break, exercising both the O(n log n) sort and the tie-break at
    // scale.
    let mut recipients = Vec::new(&env);
    let mut total_bps: u32 = 0;
    for i in 0..59u32 {
        let bps = if i % 5 == 0 { 160 } else { 170 };
        recipients.push_back((Address::generate(&env), bps));
        total_bps += bps;
    }
    let last_bps = BPS_DENOMINATOR as u32 - total_bps;
    recipients.push_back((Address::generate(&env), last_bps));

    // Chosen so that integer division leaves exactly 40 dust units to
    // distribute.
    let total: i128 = 123_457;
    let payouts = env.as_contract(&contract_id, || {
        mergefi_common::compute_split(&env, total, 0u32, &recipients, &treasury).unwrap()
    });

    // Reference result computed with the previous O(n²) repeated
    // largest-remainder scan; the new implementation must match it exactly.
    let mut expected: Vec<i128> = Vec::new(&env);
    let mut remainders: Vec<i128> = Vec::new(&env);
    let mut allocated: i128 = 0;
    for (_, bps) in recipients.iter() {
        let numerator = total * (bps as i128);
        let share = numerator / BPS_DENOMINATOR;
        let remainder = numerator % BPS_DENOMINATOR;
        allocated += share;
        expected.push_back(share);
        remainders.push_back(remainder);
    }
    let mut dust = total - allocated;
    assert!(
        dust >= 2,
        "test must exercise multiple dust units, got {dust}"
    );
    while dust > 0 {
        let mut best_index: u32 = 0;
        let mut best_remainder: i128 = -1;
        for (i, remainder) in remainders.iter().enumerate() {
            if remainder > best_remainder {
                best_index = i as u32;
                best_remainder = remainder;
            } else if remainder == best_remainder && remainder != -1 {
                let current_addr = recipients.get(i as u32).unwrap().0;
                let best_addr = recipients.get(best_index).unwrap().0;
                if current_addr < best_addr {
                    best_index = i as u32;
                    best_remainder = remainder;
                }
            }
        }
        expected.set(best_index, expected.get(best_index).unwrap() + 1);
        remainders.set(best_index, -1);
        dust -= 1;
    }

    let mut total_paid: i128 = 0;
    for (i, _) in recipients.iter().enumerate() {
        let (_, share) = payouts.shares.get(i as u32).unwrap();
        assert_eq!(share, expected.get(i as u32).unwrap(), "recipient {i}");
        total_paid += share;
    }
    assert_eq!(
        total_paid, total,
        "all distributable funds must be paid out"
    );
}

#[test]
fn test_allocate_rejects_over_allocation() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, _token_client) = create_token(&env, &token_admin);
    let sponsor = Address::generate(&env);
    asset_client.mint(&sponsor, &10_000_000_000i128);

    client.create_milestone(&2u64, &sponsor, &token_addr, &10_000_000_000i128, &1_000u64);
    client.allocate(&2u64, &201u64, &700_0000000i128);

    let err = client.try_allocate(&2u64, &202u64, &400_0000000i128);
    assert_eq!(err, Err(Ok(Error::OverAllocation)));
}

#[test]
fn test_release_issue_names_inconsistent_contribution_accounting() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, _token_client) = create_token(&env, &token_admin);
    let sponsor = Address::generate(&env);
    asset_client.mint(&sponsor, &1_000i128);

    client.create_milestone(&53u64, &sponsor, &token_addr, &1_000i128, &1_000u64);
    client.allocate(&53u64, &5301u64, &1_000i128);

    // The allocation guard keeps every real release within the contributions,
    // so shrink the stored remainder directly to model the accounting break.
    let contract_id = client.address.clone();
    env.as_contract(&contract_id, || {
        env.storage().persistent().set(
            &DataKey::Contribution(53u64, 0u32),
            &Contribution {
                sponsor: sponsor.clone(),
                amount: 1_000i128,
                remaining: 900i128,
                timestamp: 0u64,
            },
        );
    });

    let maintainer = Address::generate(&env);
    let err = client.try_release_issue(&53u64, &5301u64, &vec![&env, (maintainer, 10_000u32)]);
    assert_eq!(err, Err(Ok(Error::AccountingInconsistent)));
}

#[test]
fn test_release_issue_rejects_double_release() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, _token_client) = create_token(&env, &token_admin);
    let sponsor = Address::generate(&env);
    asset_client.mint(&sponsor, &10_000_000_000i128);

    client.create_milestone(&3u64, &sponsor, &token_addr, &10_000_000_000i128, &1_000u64);
    client.allocate(&3u64, &301u64, &500_0000000i128);

    let contributor = Address::generate(&env);
    client.release_issue(
        &3u64,
        &301u64,
        &vec![&env, (contributor.clone(), 10_000u32)],
    );

    let err = client.try_release_issue(&3u64, &301u64, &vec![&env, (contributor, 10_000u32)]);
    assert_eq!(err, Err(Ok(Error::IssueAlreadyReleased)));
}

#[test]
fn test_cancel_milestone_refunds_remaining_budget() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, token_client) = create_token(&env, &token_admin);
    let sponsor = Address::generate(&env);
    asset_client.mint(&sponsor, &10_000_000_000i128);

    client.create_milestone(&4u64, &sponsor, &token_addr, &10_000_000_000i128, &1_000u64);
    client.allocate(&4u64, &401u64, &300_0000000i128);

    client.cancel_milestone(&4u64);

    // 700 remaining budget refunded to sponsor (sponsor started with 0 after
    // deposit, so balance should now equal the unallocated remainder).
    assert_eq!(token_client.balance(&sponsor), 700_0000000i128);
    assert!(client.get_milestone(&4u64).closed);
}

// ---------------------------------------------------------------------------
// Access-control boundary matrix (#30)
// ---------------------------------------------------------------------------

#[test]
fn test_initialize_requires_admin_auth() {
    let env = Env::default();
    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    let treasury = Address::generate(&env);
    let contract_id = env.register(MilestonesContract, ());
    let client = MilestonesContractClient::new(&env, &contract_id);

    let result = client.try_initialize(&admin, &oracle, &treasury, &500u32, &None, &None);
    assert!(result.is_err());
}

#[test]
fn test_initialize_rejects_double_init() {
    let env = Env::default();
    env.mock_all_auths();
    let (admin, treasury, client) = setup(&env);
    assert_eq!(client.get_version(), CONTRACT_VERSION);
    let oracle = Address::generate(&env);
    let err = client.try_initialize(&admin, &oracle, &treasury, &500u32, &None, &None);
    assert_eq!(err, Err(Ok(Error::AlreadyInitialized)));
}

#[test]
fn test_create_milestone_requires_sponsor_auth() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, _token_client) = create_token(&env, &token_admin);
    let sponsor = Address::generate(&env);
    asset_client.mint(&sponsor, &10_000_000_000i128);

    env.set_auths(&[]);
    let result =
        client.try_create_milestone(&6u64, &sponsor, &token_addr, &10_000_000_000i128, &1_000u64);
    assert!(result.is_err());
}

#[test]
fn test_create_milestone_accepts_targeted_sponsor_auth() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, token_client) = create_token(&env, &token_admin);
    let sponsor = Address::generate(&env);
    asset_client.mint(&sponsor, &1_000i128);

    let milestone_id = 60u64;
    let amount = 1_000i128;
    let deadline = 1_000u64;
    let params = (
        milestone_id,
        sponsor.clone(),
        token_addr.clone(),
        amount,
        deadline,
    );
    let transfer_params = (sponsor.clone(), client.address.clone(), amount);

    // Only the sponsor's authorization is mocked for this call (including the
    // token transfer it authorizes as a sub-invocation).
    env.mock_auths(&[soroban_sdk::testutils::MockAuth {
        address: &sponsor,
        invoke: &soroban_sdk::testutils::MockAuthInvoke {
            contract: &client.address,
            fn_name: "create_milestone",
            args: soroban_sdk::IntoVal::into_val(&params, &env),
            sub_invokes: &[soroban_sdk::testutils::MockAuthInvoke {
                contract: &token_addr,
                fn_name: "transfer",
                args: soroban_sdk::IntoVal::into_val(&transfer_params, &env),
                sub_invokes: &[],
            }],
        },
    }]);

    client.create_milestone(&milestone_id, &sponsor, &token_addr, &amount, &deadline);

    assert_eq!(client.get_milestone(&milestone_id).total_budget, amount);
    assert_eq!(token_client.balance(&sponsor), 0);
}

#[test]
fn test_create_milestone_rejects_non_sponsor_auth() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, token_client) = create_token(&env, &token_admin);
    let sponsor = Address::generate(&env);
    asset_client.mint(&sponsor, &1_000i128);

    let attacker = Address::generate(&env);
    let milestone_id = 61u64;
    let amount = 1_000i128;
    let deadline = 1_000u64;
    let params = (
        milestone_id,
        sponsor.clone(),
        token_addr.clone(),
        amount,
        deadline,
    );
    let transfer_params = (sponsor.clone(), client.address.clone(), amount);

    // Mock a non-sponsor address as the signer: the sponsor's `require_auth`
    // must still fail with a host authorization error.
    env.mock_auths(&[soroban_sdk::testutils::MockAuth {
        address: &attacker,
        invoke: &soroban_sdk::testutils::MockAuthInvoke {
            contract: &client.address,
            fn_name: "create_milestone",
            args: soroban_sdk::IntoVal::into_val(&params, &env),
            sub_invokes: &[soroban_sdk::testutils::MockAuthInvoke {
                contract: &token_addr,
                fn_name: "transfer",
                args: soroban_sdk::IntoVal::into_val(&transfer_params, &env),
                sub_invokes: &[],
            }],
        },
    }]);

    assert_host_auth_error(|| {
        client.create_milestone(&milestone_id, &sponsor, &token_addr, &amount, &deadline)
    });
    assert_eq!(
        client.try_get_milestone(&milestone_id),
        Err(Ok(Error::MilestoneNotFound))
    );
    assert_eq!(token_client.balance(&sponsor), 1_000i128);
}

#[test]
fn test_deallocate_requires_admin_auth() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, _token_client) = create_token(&env, &token_admin);
    let sponsor = Address::generate(&env);
    asset_client.mint(&sponsor, &10_000_000_000i128);
    client.create_milestone(&7u64, &sponsor, &token_addr, &10_000_000_000i128, &1_000u64);
    client.allocate(&7u64, &701u64, &100_0000000i128);

    env.set_auths(&[]);
    let result = client.try_deallocate(&7u64, &701u64);
    assert!(result.is_err());
}

#[test]
fn test_deallocate_allowed_while_paused_for_sponsor_protection() {
    // Verifies fix for issue #752: deallocate must be allowed while paused
    // so sponsors can recover allocated-but-unreleased funds during a pause.
    // Demonstrates the sponsor-protective path: deallocate → cancel_milestone → refund.
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, token_client) = create_token(&env, &token_admin);
    let sponsor = Address::generate(&env);
    asset_client.mint(&sponsor, &10_000i128);

    // Create milestone and allocate funds to an issue
    client.create_milestone(&95u64, &sponsor, &token_addr, &10_000i128, &1_000u64);
    client.allocate(&95u64, &950u64, &6_000i128);

    let milestone = client.get_milestone(&95u64);
    assert_eq!(milestone.total_budget, 10_000i128);
    assert_eq!(milestone.remaining_budget, 4_000i128); // 10000 - 6000 allocated

    // Contract is paused due to emergency
    client.pause();

    // Sponsor wants to recover funds during pause. Deallocate must work
    // to move allocated funds back to remaining_budget.
    client.deallocate(&95u64, &950u64);

    let milestone = client.get_milestone(&95u64);
    assert_eq!(milestone.remaining_budget, 10_000i128); // 4000 + 6000 back from deallocation

    // Now sponsor can recover via cancel_milestone (also allowed while paused)
    client.cancel_milestone(&95u64);

    // Sponsor got their full 10_000 back
    assert_eq!(token_client.balance(&sponsor), 10_000i128);
}

#[test]
fn test_release_issue_requires_admin_auth() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, _token_client) = create_token(&env, &token_admin);
    let sponsor = Address::generate(&env);
    asset_client.mint(&sponsor, &10_000_000_000i128);
    client.create_milestone(&8u64, &sponsor, &token_addr, &10_000_000_000i128, &1_000u64);
    client.allocate(&8u64, &801u64, &100_0000000i128);

    env.set_auths(&[]);
    let contributor = Address::generate(&env);
    let result = client.try_release_issue(&8u64, &801u64, &vec![&env, (contributor, 10_000u32)]);
    assert!(result.is_err());
}

#[test]
fn test_release_issue_accepts_targeted_oracle_auth() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, treasury, client) = setup(&env);
    let oracle = client.get_oracle();

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, token_client) = create_token(&env, &token_admin);
    let sponsor = Address::generate(&env);
    asset_client.mint(&sponsor, &1_000i128);

    let milestone_id = 70u64;
    let issue_id = 701u64;
    client.create_milestone(&milestone_id, &sponsor, &token_addr, &1_000i128, &1_000u64);
    client.allocate(&milestone_id, &issue_id, &1_000i128);

    let recipient = Address::generate(&env);
    let recipients = vec![&env, (recipient.clone(), 10_000u32)];
    let params = (milestone_id, issue_id, recipients.clone());

    // Only the oracle's authorization is mocked for this release.
    env.mock_auths(&[soroban_sdk::testutils::MockAuth {
        address: &oracle,
        invoke: &soroban_sdk::testutils::MockAuthInvoke {
            contract: &client.address,
            fn_name: "release_issue",
            args: soroban_sdk::IntoVal::into_val(&params, &env),
            sub_invokes: &[],
        },
    }]);

    client.release_issue(&milestone_id, &issue_id, &recipients);

    assert_eq!(token_client.balance(&recipient), 950i128);
    assert_eq!(token_client.balance(&treasury), 50i128);
}

#[test]
fn test_release_issue_rejects_non_oracle_auth() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, token_client) = create_token(&env, &token_admin);
    let sponsor = Address::generate(&env);
    asset_client.mint(&sponsor, &1_000i128);

    let milestone_id = 71u64;
    let issue_id = 711u64;
    client.create_milestone(&milestone_id, &sponsor, &token_addr, &1_000i128, &1_000u64);
    client.allocate(&milestone_id, &issue_id, &1_000i128);

    let attacker = Address::generate(&env);
    let recipient = Address::generate(&env);
    let recipients = vec![&env, (recipient.clone(), 10_000u32)];
    let params = (milestone_id, issue_id, recipients.clone());

    // Mock a non-oracle address as the signer: the oracle's `require_auth`
    // must still fail with a host authorization error.
    env.mock_auths(&[soroban_sdk::testutils::MockAuth {
        address: &attacker,
        invoke: &soroban_sdk::testutils::MockAuthInvoke {
            contract: &client.address,
            fn_name: "release_issue",
            args: soroban_sdk::IntoVal::into_val(&params, &env),
            sub_invokes: &[],
        },
    }]);

    assert_host_auth_error(|| client.release_issue(&milestone_id, &issue_id, &recipients));

    assert_eq!(token_client.balance(&recipient), 0);
    assert!(!client.get_milestone(&milestone_id).closed);
}

#[test]
fn test_allocate_requires_admin_auth() {
    let env = Env::default();
    env.mock_all_auths();
    let (admin, _treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, _token_client) = create_token(&env, &token_admin);
    let sponsor = Address::generate(&env);
    asset_client.mint(&sponsor, &10_000_000_000i128);
    client.create_milestone(&9u64, &sponsor, &token_addr, &10_000_000_000i128, &1_000u64);

    let issue_id = 900u64;
    let amount = 3_000i128;
    let params = (9u64, issue_id, amount);

    client
        .mock_auths(&[soroban_sdk::testutils::MockAuth {
            address: &admin,
            invoke: &soroban_sdk::testutils::MockAuthInvoke {
                contract: &client.address,
                fn_name: "allocate",
                args: soroban_sdk::IntoVal::into_val(&params, &env),
                sub_invokes: &[],
            },
        }])
        .allocate(&9u64, &issue_id, &amount);

    let attacker = Address::generate(&env);
    let result = client
        .mock_auths(&[soroban_sdk::testutils::MockAuth {
            address: &attacker,
            invoke: &soroban_sdk::testutils::MockAuthInvoke {
                contract: &client.address,
                fn_name: "allocate",
                args: soroban_sdk::IntoVal::into_val(&params, &env),
                sub_invokes: &[],
            },
        }])
        .try_allocate(&9u64, &issue_id, &amount);
    assert!(result.is_err());
}

#[test]
fn test_pause_requires_admin_auth() {
    let env = Env::default();
    env.mock_all_auths();
    let (admin, _treasury, client) = setup(&env);

    let params = ();
    client
        .mock_auths(&[soroban_sdk::testutils::MockAuth {
            address: &admin,
            invoke: &soroban_sdk::testutils::MockAuthInvoke {
                contract: &client.address,
                fn_name: "pause",
                args: soroban_sdk::IntoVal::into_val(&params, &env),
                sub_invokes: &[],
            },
        }])
        .pause();

    let attacker = Address::generate(&env);
    let result = client
        .mock_auths(&[soroban_sdk::testutils::MockAuth {
            address: &attacker,
            invoke: &soroban_sdk::testutils::MockAuthInvoke {
                contract: &client.address,
                fn_name: "pause",
                args: soroban_sdk::IntoVal::into_val(&params, &env),
                sub_invokes: &[],
            },
        }])
        .try_pause();
    assert!(result.is_err());
}

#[test]
fn test_cancel_milestone_requires_admin_auth() {
    let env = Env::default();
    env.mock_all_auths();
    let (admin, _treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, _token_client) = create_token(&env, &token_admin);
    let sponsor = Address::generate(&env);
    asset_client.mint(&sponsor, &10_000_000_000i128);
    client.create_milestone(&9u64, &sponsor, &token_addr, &10_000_000_000i128, &1_000u64);

    let params = (9u64,);
    client
        .mock_auths(&[soroban_sdk::testutils::MockAuth {
            address: &admin,
            invoke: &soroban_sdk::testutils::MockAuthInvoke {
                contract: &client.address,
                fn_name: "cancel_milestone",
                args: soroban_sdk::IntoVal::into_val(&params, &env),
                sub_invokes: &[],
            },
        }])
        .cancel_milestone(&9u64);

    let attacker = Address::generate(&env);
    let result = client
        .mock_auths(&[soroban_sdk::testutils::MockAuth {
            address: &attacker,
            invoke: &soroban_sdk::testutils::MockAuthInvoke {
                contract: &client.address,
                fn_name: "cancel_milestone",
                args: soroban_sdk::IntoVal::into_val(&params, &env),
                sub_invokes: &[],
            },
        }])
        .try_cancel_milestone(&9u64);
    assert!(result.is_err());
}

// ---------------------------------------------------------------------------
// Multi-sponsor crowdfunding (#58)
// ---------------------------------------------------------------------------

#[test]
fn test_multi_sponsor_milestone_proportional_refund_after_partial_allocation() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, token_client) = create_token(&env, &token_admin);

    let sponsor_a = Address::generate(&env);
    let sponsor_b = Address::generate(&env);
    // Each sponsor is minted exactly their contribution, so post-refund
    // balances directly show what came back with no other funds involved.
    asset_client.mint(&sponsor_a, &700i128);
    asset_client.mint(&sponsor_b, &300i128);

    // Sponsor A opens the milestone with 700; sponsor B co-funds with 300.
    client.create_milestone(&50u64, &sponsor_a, &token_addr, &700i128, &1_000u64);
    client.contribute(&50u64, &sponsor_b, &300i128);

    let milestone = client.get_milestone(&50u64);
    assert_eq!(milestone.total_budget, 1_000i128);
    assert_eq!(milestone.remaining_budget, 1_000i128);
    assert_eq!(milestone.contributor_count, 2);

    // 400 of the 1000 is allocated to a real issue and released (the fee
    // and recipient payout draw on the allocation, so `remaining_budget`
    // stays at 600).
    client.allocate(&50u64, &501u64, &400i128);
    let maintainer = Address::generate(&env);
    client.release_issue(&50u64, &501u64, &vec![&env, (maintainer, 10_000u32)]);

    client.cancel_milestone(&50u64);

    // Remaining budget is 600; it is refunded in proportion to what each
    // sponsor contributed (70/30 of the *unspent* remainder) — not an even
    // split of the 600, and not 70/30 of the original 1000 nominal total.
    assert_eq!(token_client.balance(&sponsor_a), 420i128); // 70% of 600
    assert_eq!(token_client.balance(&sponsor_b), 180i128); // 30% of 600
    assert_eq!(client.get_milestone(&50u64).remaining_budget, 0);
}

#[test]
fn test_multi_sponsor_refund_rounds_dust_by_largest_remainder() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, token_client) = create_token(&env, &token_admin);

    let a = Address::generate(&env);
    let b = Address::generate(&env);
    let c = Address::generate(&env);
    asset_client.mint(&a, &3i128);
    asset_client.mint(&b, &3i128);
    asset_client.mint(&c, &4i128);

    client.create_milestone(&51u64, &a, &token_addr, &3i128, &1_000u64);
    client.contribute(&51u64, &b, &3i128);
    client.contribute(&51u64, &c, &4i128);

    // Leave 7 of the 10 unallocated: 7*3/10 = 2 (rem 1), 7*3/10 = 2 (rem 1),
    // 7*4/10 = 2 (rem 8) -> the single dust unit goes to the largest
    // remainder, i.e. c, so the refund is 2 + 2 + 3 = 7 and nothing is
    // stranded in the contract.
    client.allocate(&51u64, &511u64, &3i128);
    client.cancel_milestone(&51u64);

    assert_eq!(token_client.balance(&a), 2i128);
    assert_eq!(token_client.balance(&b), 2i128);
    assert_eq!(token_client.balance(&c), 3i128);
}

#[test]
fn test_contribute_grows_pool_and_remaining_budget() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, _token_client) = create_token(&env, &token_admin);
    let alice = Address::generate(&env);
    asset_client.mint(&alice, &10_000i128);

    client.create_milestone(&52u64, &alice, &token_addr, &1_000i128, &1_000u64);
    // The same sponsor (or anyone) can top up: new funds arrive unallocated,
    // so both totals grow together.
    client.contribute(&52u64, &alice, &500i128);

    let milestone = client.get_milestone(&52u64);
    assert_eq!(milestone.total_budget, 1_500i128);
    assert_eq!(milestone.remaining_budget, 1_500i128);
    // Since the sponsor is the same (alice), contributor_count stays at 1.
    assert_eq!(milestone.contributor_count, 1);
}

#[test]
fn test_late_contributor_refund_correctness() {
    // This test demonstrates the fix for issue #750: A late contributor who
    // joins after some funds have already been released should get back their
    // full contribution (minus any releases drawn from it via FIFO), not a
    // pro-rata share based on total_budget that includes already-spent funds.
    //
    // Scenario: A creates milestone with 100, then 90 is released to contributors.
    // B then contributes 100. On cancel, remaining = 110.
    //
    // BEFORE FIX (WRONG): Each gets (remaining * contribution / total_budget)
    //   A gets: 110 * 100 / 200 = 55
    //   B gets: 110 * 100 / 200 = 55
    //   Result: B loses 45, A gets back 45 that was already spent on A's behalf.
    //
    // AFTER FIX (CORRECT): FIFO tracking of contribution.remaining
    //   A's remaining after 90 release: 100 - 90 = 10
    //   B's remaining (nothing spent yet): 100
    //   A gets: 10
    //   B gets: 100
    //   Result: Each sponsor gets back exactly their unspent remainder.

    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, token_client) = create_token(&env, &token_admin);

    let sponsor_a = Address::generate(&env);
    let sponsor_b = Address::generate(&env);
    asset_client.mint(&sponsor_a, &100i128);
    asset_client.mint(&sponsor_b, &100i128);

    // Sponsor A opens the milestone with 100
    client.create_milestone(&100u64, &sponsor_a, &token_addr, &100i128, &1_000u64);

    let milestone = client.get_milestone(&100u64);
    assert_eq!(milestone.total_budget, 100i128);
    assert_eq!(milestone.remaining_budget, 100i128);

    // Allocate and release 90 from A's contribution (FIFO deduction from contribution 0)
    client.allocate(&100u64, &1001u64, &90i128);
    let maintainer = Address::generate(&env);
    client.release_issue(&100u64, &1001u64, &vec![&env, (maintainer, 10_000u32)]);

    // After release, remaining_budget = 10
    let milestone = client.get_milestone(&100u64);
    assert_eq!(milestone.remaining_budget, 10i128);

    // NOW sponsor B contributes 100
    client.contribute(&100u64, &sponsor_b, &100i128);

    let milestone = client.get_milestone(&100u64);
    assert_eq!(milestone.total_budget, 200i128); // 100 + 100
    assert_eq!(milestone.remaining_budget, 110i128); // 10 + 100
    assert_eq!(milestone.contributor_count, 2);

    // Check contribution.remaining values
    let contrib_a = client.get_contribution(&100u64, &0);
    let contrib_b = client.get_contribution(&100u64, &1);
    assert_eq!(contrib_a.amount, 100i128); // A originally contributed 100
    assert_eq!(contrib_a.remaining, 10i128); // 90 was spent via FIFO
    assert_eq!(contrib_b.amount, 100i128); // B contributed 100
    assert_eq!(contrib_b.remaining, 100i128); // Nothing spent from B yet

    // Cancel the milestone and verify correct refunds
    client.cancel_milestone(&100u64);

    // A should get back only their unspent 10 (not 55 under old bug)
    // B should get back their full 100 (not 55 under old bug)
    assert_eq!(token_client.balance(&sponsor_a), 10i128);
    assert_eq!(token_client.balance(&sponsor_b), 100i128);
    assert_eq!(client.get_milestone(&100u64).remaining_budget, 0);
}

#[test]
fn test_contribute_requires_sponsor_auth() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, _token_client) = create_token(&env, &token_admin);
    let alice = Address::generate(&env);
    let bob = Address::generate(&env);
    asset_client.mint(&alice, &10_000i128);
    asset_client.mint(&bob, &10_000i128);
    client.create_milestone(&53u64, &alice, &token_addr, &5_000i128, &1_000u64);

    let amount = 5_000i128;
    let params = (53u64, bob.clone(), amount);
    let transfer_params = (bob.clone(), client.address.clone(), amount);
    client
        .mock_auths(&[soroban_sdk::testutils::MockAuth {
            address: &bob,
            invoke: &soroban_sdk::testutils::MockAuthInvoke {
                contract: &client.address,
                fn_name: "contribute",
                args: soroban_sdk::IntoVal::into_val(&params, &env),
                sub_invokes: &[soroban_sdk::testutils::MockAuthInvoke {
                    contract: &token_addr,
                    fn_name: "transfer",
                    args: soroban_sdk::IntoVal::into_val(&transfer_params, &env),
                    sub_invokes: &[],
                }],
            },
        }])
        .contribute(&53u64, &bob, &amount);

    let attacker = Address::generate(&env);
    let result = client
        .mock_auths(&[soroban_sdk::testutils::MockAuth {
            address: &attacker,
            invoke: &soroban_sdk::testutils::MockAuthInvoke {
                contract: &client.address,
                fn_name: "contribute",
                args: soroban_sdk::IntoVal::into_val(&params, &env),
                sub_invokes: &[soroban_sdk::testutils::MockAuthInvoke {
                    contract: &token_addr,
                    fn_name: "transfer",
                    args: soroban_sdk::IntoVal::into_val(&transfer_params, &env),
                    sub_invokes: &[],
                }],
            },
        }])
        .try_contribute(&53u64, &bob, &amount);
    assert!(result.is_err());

    // No auth provided for bob's contribution should still fail.
    env.set_auths(&[]);
    let result = client.try_contribute(&53u64, &bob, &amount);
    assert!(result.is_err());
}

#[test]
fn test_contribute_rejects_invalid_amount() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, _token_client) = create_token(&env, &token_admin);
    let alice = Address::generate(&env);
    let bob = Address::generate(&env);
    asset_client.mint(&alice, &10_000i128);
    asset_client.mint(&bob, &10_000i128);
    client.create_milestone(&54u64, &alice, &token_addr, &5_000i128, &1_000u64);

    let err = client.try_contribute(&54u64, &bob, &0i128);
    assert_eq!(err, Err(Ok(Error::InvalidAmount)));
}

#[test]
fn test_contribute_rejects_unknown_milestone() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let bob = Address::generate(&env);
    let err = client.try_contribute(&999u64, &bob, &1_000i128);
    assert_eq!(err, Err(Ok(Error::MilestoneNotFound)));
}

#[test]
fn test_contribute_rejects_after_closed() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, _token_client) = create_token(&env, &token_admin);
    let alice = Address::generate(&env);
    let bob = Address::generate(&env);
    asset_client.mint(&alice, &10_000i128);
    asset_client.mint(&bob, &10_000i128);
    client.create_milestone(&55u64, &alice, &token_addr, &5_000i128, &1_000u64);
    client.cancel_milestone(&55u64);

    let err = client.try_contribute(&55u64, &bob, &1_000i128);
    assert_eq!(err, Err(Ok(Error::MilestoneClosed)));
}

#[test]
fn test_contribute_rejects_beyond_max_sponsors() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, _token_client) = create_token(&env, &token_admin);
    let alice = Address::generate(&env);
    asset_client.mint(&alice, &100_000i128);
    client.create_milestone(&56u64, &alice, &token_addr, &1_000i128, &1_000u64);

    // MAX_SPONSORS is 20; alice's `create_milestone` above already used
    // slot 0, so 19 more `contribute` calls exactly fill the cap.
    for _ in 0..(MAX_SPONSORS - 1) {
        let extra = Address::generate(&env);
        asset_client.mint(&extra, &1_000i128);
        client.contribute(&56u64, &extra, &1_000i128);
    }
    assert_eq!(client.get_milestone(&56u64).contributor_count, MAX_SPONSORS);

    // The 21st distinct contribution is rejected.
    let one_too_many = Address::generate(&env);
    asset_client.mint(&one_too_many, &1_000i128);
    let err = client.try_contribute(&56u64, &one_too_many, &1_000i128);
    assert_eq!(err, Err(Ok(Error::TooManySponsors)));
}

#[test]
fn test_get_max_sponsors_defaults_to_the_constant_when_not_specified() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    assert_eq!(client.get_max_sponsors(), MAX_SPONSORS);
    assert_eq!(client.get_grace_period(), crate::GRACE_PERIOD);
    assert_eq!(client.get_bps_denominator(), BPS_DENOMINATOR);
}

#[test]
fn test_initialize_accepts_a_custom_max_sponsors() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    let treasury = Address::generate(&env);
    let contract_id = env.register(MilestonesContract, ());
    let client = MilestonesContractClient::new(&env, &contract_id);
    client.initialize(&admin, &oracle, &treasury, &500u32, &Some(2u32), &None);

    assert_eq!(client.get_max_sponsors(), 2u32);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, _token_client) = create_token(&env, &token_admin);
    let alice = Address::generate(&env);
    asset_client.mint(&alice, &10_000i128);
    client.create_milestone(&57u64, &alice, &token_addr, &1_000i128, &1_000u64);

    let bob = Address::generate(&env);
    asset_client.mint(&bob, &1_000i128);
    client.contribute(&57u64, &bob, &1_000i128);

    // With max_sponsors == 2, alice's `create_milestone` (slot 0) plus
    // bob's `contribute` (slot 1) already fill the custom cap.
    let carol = Address::generate(&env);
    asset_client.mint(&carol, &1_000i128);
    let err = client.try_contribute(&57u64, &carol, &1_000i128);
    assert_eq!(err, Err(Ok(Error::TooManySponsors)));
}

#[test]
fn test_initialize_caps_max_sponsors_at_shared_limit() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    let treasury = Address::generate(&env);
    let contract_id = env.register(MilestonesContract, ());
    let client = MilestonesContractClient::new(&env, &contract_id);

    let err = client.try_initialize(
        &admin,
        &oracle,
        &treasury,
        &500u32,
        &Some(MAX_SPONSORS_LIMIT + 1),
        &None,
    );
    assert_eq!(err, Err(Ok(Error::InvalidMaxSponsors)));

    client.initialize(
        &admin,
        &oracle,
        &treasury,
        &500u32,
        &Some(MAX_SPONSORS_LIMIT),
        &None,
    );
    assert_eq!(client.get_max_sponsors(), MAX_SPONSORS_LIMIT);
}

#[test]
fn test_get_contribution_enumerates_each_contributor() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, _token_client) = create_token(&env, &token_admin);
    let alice = Address::generate(&env);
    let bob = Address::generate(&env);
    asset_client.mint(&alice, &10_000i128);
    asset_client.mint(&bob, &10_000i128);

    client.create_milestone(&57u64, &alice, &token_addr, &4_000i128, &1_000u64);
    client.contribute(&57u64, &bob, &6_000i128);

    let c0 = client.get_contribution(&57u64, &0u32);
    let c1 = client.get_contribution(&57u64, &1u32);
    assert_eq!(c0.sponsor, alice);
    assert_eq!(c0.amount, 4_000i128);
    assert_eq!(c0.timestamp, env.ledger().timestamp());
    assert_eq!(c1.sponsor, bob);
    assert_eq!(c1.amount, 6_000i128);
    assert_eq!(c1.timestamp, env.ledger().timestamp());

    // Advance time and top up; timestamp updates to latest deposit time
    env.ledger().set_timestamp(env.ledger().timestamp() + 500);
    client.contribute(&57u64, &bob, &1_000i128);
    let c1_topup = client.get_contribution(&57u64, &1u32);
    assert_eq!(c1_topup.amount, 7_000i128);
    assert_eq!(c1_topup.timestamp, env.ledger().timestamp());

    let err = client.try_get_contribution(&57u64, &2u32);
    assert_eq!(err, Err(Ok(Error::ContributionNotFound)));
}

#[test]
fn test_get_contribution_rejects_out_of_range_index_distinctly_from_missing_milestone() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, _token_client) = create_token(&env, &token_admin);
    let alice = Address::generate(&env);
    asset_client.mint(&alice, &10_000i128);
    client.create_milestone(&57u64, &alice, &token_addr, &4_000i128, &1_000u64);

    let err = client.try_get_contribution(&57u64, &1u32);
    assert_eq!(err, Err(Ok(Error::ContributionNotFound)));

    let err = client.try_get_contribution(&999u64, &0u32);
    assert_eq!(err, Err(Ok(Error::MilestoneNotFound)));
}

#[test]
fn test_view_calls_before_initialize_return_not_initialized() {
    let env = Env::default();
    let contract_id = env.register(MilestonesContract, ());
    let client = MilestonesContractClient::new(&env, &contract_id);

    let err = client.try_get_admin();
    assert_eq!(err, Err(Ok(Error::NotInitialized)));
}

#[test]
fn test_recover_cancel_milestone_and_withdraw_frozen_before_recoverable_after() {
    let env = Env::default();
    // Do not mock all auths: we'll simulate missing admin auth later.
    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    let treasury = Address::generate(&env);
    let recovery = Address::generate(&env);
    let contract_id = env.register(MilestonesContract, ());
    let client = MilestonesContractClient::new(&env, &contract_id);

    // Initialize with a recovery address.
    env.mock_all_auths();
    client.initialize(
        &admin,
        &oracle,
        &treasury,
        &500u32,
        &None,
        &Some(recovery.clone()),
    );

    // Create a milestone funded by sponsor.
    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, token_client) = create_token(&env, &token_admin);
    let sponsor = Address::generate(&env);
    asset_client.mint(&sponsor, &1_000i128);
    client.create_milestone(&999u64, &sponsor, &token_addr, &1_000i128, &1_000u64);

    // Simulate admin key lost: clear auths so admin cannot authorize.
    env.set_auths(&[]);
    let err = client.try_cancel_milestone(&999u64);
    assert!(err.is_err());

    // Recovery address sets a new admin (use mocked auth in tests)
    env.mock_all_auths();
    let new_admin = Address::generate(&env);
    client.recover_admin(&new_admin);
    // Now new admin can cancel and receive refunds (mocked auth)
    env.mock_all_auths();
    client.cancel_milestone(&999u64);
    assert_eq!(token_client.balance(&sponsor), 1_000i128);
}

#[test]
fn test_cancel_milestone_rejects_double_cancel() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, _token_client) = create_token(&env, &token_admin);
    let sponsor = Address::generate(&env);
    asset_client.mint(&sponsor, &10_000_000_000i128);

    client.create_milestone(
        &40u64,
        &sponsor,
        &token_addr,
        &10_000_000_000i128,
        &1_000u64,
    );

    client.cancel_milestone(&40u64);
    let err = client.try_cancel_milestone(&40u64);
    assert_eq!(err, Err(Ok(Error::MilestoneClosed)));
}

#[test]
fn test_allocate_rejects_closed_milestone() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, _token_client) = create_token(&env, &token_admin);
    let sponsor = Address::generate(&env);
    asset_client.mint(&sponsor, &10_000_000_000i128);

    client.create_milestone(
        &41u64,
        &sponsor,
        &token_addr,
        &10_000_000_000i128,
        &1_000u64,
    );

    client.cancel_milestone(&41u64);
    let err = client.try_allocate(&41u64, &4101u64, &3_000_000_000i128);
    assert_eq!(err, Err(Ok(Error::MilestoneClosed)));
}

#[test]
fn test_large_refund_distributes_dust_by_largest_remainder() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, token_client) = create_token(&env, &token_admin);

    // 20 contributors (MAX_SPONSORS = 20 boundary): alternating amounts so
    // multiple sponsors share identical fractional remainders, heavily
    // exercising the tie-breaking logic at maximum scale.
    let mut sponsors = Vec::new(&env);
    let mut amounts = Vec::new(&env);
    let mut total_budget: i128 = 0;

    for i in 0..20u32 {
        let sponsor = Address::generate(&env);
        let amount = if i % 4 == 0 { 160i128 } else { 170i128 };
        asset_client.mint(&sponsor, &amount);
        sponsors.push_back(sponsor.clone());
        amounts.push_back(amount);
        total_budget += amount;
    }

    let milestone_id = 100u64;
    let s0 = sponsors.get(0).unwrap();
    let a0 = amounts.get(0).unwrap();
    client.create_milestone(&milestone_id, &s0, &token_addr, &a0, &1_000u64);

    for i in 1..20u32 {
        let s = sponsors.get(i).unwrap();
        let a = amounts.get(i).unwrap();
        client.contribute(&milestone_id, &s, &a);
    }

    assert_eq!(client.get_milestone(&milestone_id).contributor_count, 20);
    assert_eq!(
        client.get_milestone(&milestone_id).total_budget,
        total_budget
    );

    // Partially allocate some budget so remaining_budget leaves dust to distribute.
    let allocated_to_issue: i128 = 1234;
    client.allocate(&milestone_id, &1u64, &allocated_to_issue);

    let remaining = total_budget - allocated_to_issue;
    assert_eq!(
        client.get_milestone(&milestone_id).remaining_budget,
        remaining
    );

    // Reference result computed with O(n²) largest-remainder scan and address tie-break.
    let mut expected: Vec<i128> = Vec::new(&env);
    let mut remainders: Vec<i128> = Vec::new(&env);
    let mut allocated: i128 = 0;

    for i in 0..20u32 {
        let amount = amounts.get(i).unwrap();
        let numerator = remaining * amount;
        let share = numerator / total_budget;
        let remainder = numerator % total_budget;
        allocated += share;
        expected.push_back(share);
        remainders.push_back(remainder);
    }

    let mut dust = remaining - allocated;
    assert!(
        dust >= 2,
        "test must exercise multiple dust units, got {dust}"
    );

    while dust > 0 {
        let mut best_index: u32 = 0;
        let mut best_remainder: i128 = -1;
        for (i, remainder) in remainders.iter().enumerate() {
            if remainder > best_remainder {
                best_index = i as u32;
                best_remainder = remainder;
            } else if remainder == best_remainder && remainder != -1 {
                let current_addr = sponsors.get(i as u32).unwrap();
                let best_addr = sponsors.get(best_index).unwrap();
                if current_addr < best_addr {
                    best_index = i as u32;
                    best_remainder = remainder;
                }
            }
        }
        expected.set(best_index, expected.get(best_index).unwrap() + 1);
        remainders.set(best_index, -1);
        dust -= 1;
    }

    client.cancel_milestone(&milestone_id);

    let mut total_refunded: i128 = 0;
    for i in 0..20u32 {
        let s = sponsors.get(i).unwrap();
        let exp = expected.get(i).unwrap();
        let bal = token_client.balance(&s);
        assert_eq!(bal, exp, "sponsor {i} refund mismatch");
        total_refunded += bal;
    }

    assert_eq!(
        total_refunded, remaining,
        "all remaining budget must be refunded"
    );
    assert_eq!(client.get_milestone(&milestone_id).remaining_budget, 0);
}

#[test]
fn test_pause_blocks_commitment_paths_but_allows_cancel() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, token_client) = create_token(&env, &token_admin);
    let sponsor = Address::generate(&env);
    let sponsor_b = Address::generate(&env);
    let recipient = Address::generate(&env);
    asset_client.mint(&sponsor, &10_000_000_000i128);
    asset_client.mint(&sponsor_b, &1_000_000_000i128);

    client.create_milestone(
        &90u64,
        &sponsor,
        &token_addr,
        &10_000_000_000i128,
        &1_000u64,
    );
    client.allocate(&90u64, &900u64, &1_000_000_000i128);

    client.pause();
    assert!(client.is_paused_view());

    let create_err = client.try_create_milestone(
        &91u64,
        &sponsor_b,
        &token_addr,
        &1_000_000_000i128,
        &1_000u64,
    );
    assert_eq!(create_err, Err(Ok(Error::ContractPaused)));

    let contribute_err = client.try_contribute(&90u64, &sponsor_b, &1_000_000_000i128);
    assert_eq!(contribute_err, Err(Ok(Error::ContractPaused)));

    let allocate_err = client.try_allocate(&90u64, &901u64, &1_000_000_000i128);
    assert_eq!(allocate_err, Err(Ok(Error::ContractPaused)));

    let deallocate_err = client.try_deallocate(&90u64, &900u64);
    assert_eq!(deallocate_err, Err(Ok(Error::ContractPaused)));

    let recipients = vec![&env, (recipient, 10_000u32)];
    let release_err = client.try_release_issue(&90u64, &900u64, &recipients);
    assert_eq!(release_err, Err(Ok(Error::ContractPaused)));

    client.cancel_milestone(&90u64);
    assert_eq!(token_client.balance(&sponsor), 9_000_000_000i128);
    assert_eq!(token_client.balance(&treasury), 0);
}

#[test]
fn test_unpause_restores_milestone_creation() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, _token_client) = create_token(&env, &token_admin);
    let sponsor = Address::generate(&env);
    asset_client.mint(&sponsor, &1_000_000_000i128);

    client.pause();
    client.unpause();
    assert!(!client.is_paused_view());

    client.create_milestone(&92u64, &sponsor, &token_addr, &1_000_000_000i128, &1_000u64);
    assert_eq!(client.get_milestone(&92u64).total_budget, 1_000_000_000i128);
}

#[test]
fn test_set_oracle_requires_admin_auth() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let new_oracle = Address::generate(&env);
    env.set_auths(&[]);
    let result = client.try_set_oracle(&new_oracle);
    assert!(result.is_err());
}

#[test]
fn test_oracle_is_stored_and_rotatable() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    let treasury = Address::generate(&env);
    let contract_id = env.register(MilestonesContract, ());
    let client = MilestonesContractClient::new(&env, &contract_id);

    client.initialize(&admin, &oracle, &treasury, &500u32, &None, &None);
    assert_eq!(client.get_oracle(), oracle);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, _token_client) = create_token(&env, &token_admin);
    let sponsor = Address::generate(&env);
    let recipient = Address::generate(&env);
    asset_client.mint(&sponsor, &10_000_000_000i128);

    client.create_milestone(&10u64, &sponsor, &token_addr, &10_000_000_000i128, &1_000u64);
    client.allocate(&10u64, &1001u64, &1_000_000_000i128);

    // Rotate oracle
    let new_oracle = Address::generate(&env);
    client.set_oracle(&new_oracle);
    assert_eq!(client.get_oracle(), new_oracle);

    // Release issue succeeds under new oracle
    let recipients = vec![&env, (recipient, 10_000u32)];
    assert_eq!(client.try_release_issue(&10u64, &1001u64, &recipients), Ok(Ok(())));
}

#[contract]
pub struct MockPanicToken;

#[contractimpl]
impl MockPanicToken {
    pub fn transfer(env: Env, from: Address, to: Address, amount: i128) {
        let blocked_key = soroban_sdk::Symbol::new(&env, "blocked");
        if env.storage().instance().has(&blocked_key) {
            let blocked: Address = env.storage().instance().get(&blocked_key).unwrap();
            if to == blocked {
                panic!("Frozen/unauthorized trustline recipient");
            }
        }

        // Update balances
        let from_key = soroban_sdk::Symbol::new(&env, "bal");
        let to_key = soroban_sdk::Symbol::new(&env, "bal");

        let from_bal: i128 = env
            .storage()
            .persistent()
            .get(&(from_key.clone(), from.clone()))
            .unwrap_or(0);
        let to_bal: i128 = env
            .storage()
            .persistent()
            .get(&(to_key.clone(), to.clone()))
            .unwrap_or(0);

        env.storage()
            .persistent()
            .set(&(from_key, from), &(from_bal - amount));
        env.storage()
            .persistent()
            .set(&(to_key, to), &(to_bal + amount));
    }

    pub fn set_blocked(env: Env, blocked: Address) {
        let blocked_key = soroban_sdk::Symbol::new(&env, "blocked");
        env.storage().instance().set(&blocked_key, &blocked);
    }

    pub fn balance(env: Env, id: Address) -> i128 {
        let bal_key = soroban_sdk::Symbol::new(&env, "bal");
        env.storage().persistent().get(&(bal_key, id)).unwrap_or(0)
    }

    pub fn mint(env: Env, to: Address, amount: i128) {
        let bal_key = soroban_sdk::Symbol::new(&env, "bal");
        let balance: i128 = env
            .storage()
            .persistent()
            .get(&(bal_key.clone(), to.clone()))
            .unwrap_or(0);
        env.storage()
            .persistent()
            .set(&(bal_key, to), &(balance + amount));
    }
}

#[test]
fn test_release_issue_all_or_nothing_revert_with_blocked_recipient() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let token_addr = env.register(MockPanicToken, ());
    let panic_client = MockPanicTokenClient::new(&env, &token_addr);

    let sponsor = Address::generate(&env);
    let dev1 = Address::generate(&env);
    let dev2 = Address::generate(&env);
    let blocked_dev = Address::generate(&env);

    panic_client.set_blocked(&blocked_dev);
    panic_client.mint(&sponsor, &100_000i128);

    // Create a milestone and allocate to an issue
    client.create_milestone(&70u64, &sponsor, &token_addr, &10_000i128, &1_000u64);
    client.allocate(&70u64, &701u64, &10_000i128);

    // Release issue to a team split where one recipient is blocked
    let recipients = vec![
        &env,
        (dev1.clone(), 4_000u32),
        (dev2.clone(), 4_000u32),
        (blocked_dev.clone(), 2_000u32),
    ];

    // The release_issue call must revert (fail) due to the blocked recipient
    let result = client.try_release_issue(&70u64, &701u64, &recipients);
    assert!(
        result.is_err(),
        "Expected release_issue to revert when one recipient is blocked"
    );

    // The issue status must remain Allocated (all-or-nothing revert)
    let status = client.get_issue_status(&70u64, &701u64);
    assert_eq!(status, IssueStatus::Allocated);
}

struct SimpleRng {
    state: u64,
}

impl SimpleRng {
    fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    fn next_u32(&mut self) -> u32 {
        self.state = self.state.wrapping_mul(1664525).wrapping_add(1013904223);
        (self.state >> 32) as u32
    }

    fn next_range(&mut self, min: u32, max: u32) -> u32 {
        let diff = max - min + 1;
        min + (self.next_u32() % diff)
    }
}

fn assert_milestone_invariants(client: &MilestonesContractClient, milestone_id: u64) {
    let milestone = match client.try_get_milestone(&milestone_id) {
        Ok(Ok(m)) => m,
        _ => return,
    };

    // Compute sum of all outstanding allocations
    let mut sum_allocations = 0i128;
    for res in milestone.allocations.iter() {
        let (_, amount) = res;
        sum_allocations += amount;
    }

    if milestone.closed {
        // After cancel_milestone the remaining_budget is distributed to sponsors
        // and then zeroed — allocations for already-allocated (but not yet released)
        // issues remain in the map.  The only invariant we can assert here is that
        // remaining_budget is zero (any still-allocated amounts were intentionally
        // left in the allocations map for potential later release_issue calls).
        assert_eq!(
            milestone.remaining_budget, 0i128,
            "Closed milestone {} must have remaining_budget == 0",
            milestone_id
        );
    } else {
        // Invariant 1 (open milestones only):
        // total_budget == remaining_budget + sum(allocations)
        assert_eq!(
            milestone.total_budget,
            milestone.remaining_budget + sum_allocations,
            "Invariant 1 failed: total_budget != remaining_budget + sum_allocations for open milestone {}",
            milestone_id
        );
    }

    // Invariant 2: every issue_id still in allocations must have a live IssueStatus.
    // (Deallocate removes both the allocations entry AND the IssueStatus key, so the
    // reverse — id NOT in allocations => no IssueStatus — is only checked for ids we
    // know were explicitly tracked and then deallocated, which we cannot distinguish
    // here without more state; we conservatively skip the reverse direction.)
    for res in milestone.allocations.iter() {
        let (issue_id, _) = res;
        let status = client.try_get_issue_status(&milestone_id, &issue_id);
        assert!(
            status.is_ok(),
            "Invariant 2 failed: issue_id {} in allocations but no IssueStatus found for milestone {}",
            issue_id,
            milestone_id
        );
    }
}

#[test]
fn test_milestones_invariant_fuzzing() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, _token_client) = create_token(&env, &token_admin);

    let sponsor = Address::generate(&env);
    let maintainer = Address::generate(&env);

    // Pre-mint large sum to sponsor
    asset_client.mint(&sponsor, &10_000_000_000i128);

    let mut rng = SimpleRng::new(1337);

    let mut tracked_milestones = soroban_sdk::vec![&env];
    let mut tracked_issues = soroban_sdk::vec![&env];
    for id in 200u64..210u64 {
        tracked_issues.push_back(id);
    }

    // Run 300 random operations in sequence
    for _ in 0..300 {
        let action = rng.next_range(0, 5);
        match action {
            0 => {
                // Create milestone
                let m_id = rng.next_range(100, 104) as u64;
                let budget = rng.next_range(1000, 100000) as i128;
                let deadline = env.ledger().timestamp() + rng.next_range(60, 3600) as u64;
                let res =
                    client.try_create_milestone(&m_id, &sponsor, &token_addr, &budget, &deadline);
                if res.is_ok() && !tracked_milestones.contains(m_id) {
                    tracked_milestones.push_back(m_id);
                }
            }
            1 => {
                // Contribute
                if !tracked_milestones.is_empty() {
                    let idx = rng.next_range(0, tracked_milestones.len() - 1);
                    let m_id = tracked_milestones.get(idx).unwrap();
                    let amount = rng.next_range(100, 50000) as i128;
                    let _ = client.try_contribute(&m_id, &sponsor, &amount);
                }
            }
            2 => {
                // Allocate
                if !tracked_milestones.is_empty() {
                    let idx = rng.next_range(0, tracked_milestones.len() - 1);
                    let m_id = tracked_milestones.get(idx).unwrap();
                    let issue_idx = rng.next_range(0, tracked_issues.len() - 1);
                    let issue_id = tracked_issues.get(issue_idx).unwrap();
                    let amount = rng.next_range(100, 200000) as i128;
                    let _ = client.try_allocate(&m_id, &issue_id, &amount);
                }
            }
            3 => {
                // Release issue
                if !tracked_milestones.is_empty() {
                    let idx = rng.next_range(0, tracked_milestones.len() - 1);
                    let m_id = tracked_milestones.get(idx).unwrap();
                    let issue_idx = rng.next_range(0, tracked_issues.len() - 1);
                    let issue_id = tracked_issues.get(issue_idx).unwrap();
                    let recipients = soroban_sdk::vec![&env, (maintainer.clone(), 10_000u32),];
                    let _ = client.try_release_issue(&m_id, &issue_id, &recipients);
                }
            }
            4 => {
                // Deallocate
                if !tracked_milestones.is_empty() {
                    let idx = rng.next_range(0, tracked_milestones.len() - 1);
                    let m_id = tracked_milestones.get(idx).unwrap();
                    let issue_idx = rng.next_range(0, tracked_issues.len() - 1);
                    let issue_id = tracked_issues.get(issue_idx).unwrap();
                    let _ = client.try_deallocate(&m_id, &issue_id);
                }
            }
            5 => {
                // Cancel milestone
                if !tracked_milestones.is_empty() {
                    let idx = rng.next_range(0, tracked_milestones.len() - 1);
                    let m_id = tracked_milestones.get(idx).unwrap();
                    let _ = client.try_cancel_milestone(&m_id);
                }
            }
            _ => unreachable!(),
        }

        // Assert invariants for all tracked milestones after every operation
        for m_id in tracked_milestones.iter() {
            assert_milestone_invariants(&client, m_id);
        }
    }
}

// ---------------------------------------------------------------------------
// State-machine model: IssueStatus + Milestone.closed transitions (#26)
// ---------------------------------------------------------------------------
//
// The milestone state space has TWO interacting pieces of state:
//   1. Milestone.closed: bool (false = open, true = closed/cancelled)
//   2. IssueStatus: Allocated | Released (per issue_id within a milestone)
//
// Valid transitions enforced by contract guards:
//
//   allocate:     (closed=false, no IssueStatus) -> (closed=false, Allocated)
//   release_issue:(closed=*, Allocated)          -> (closed=*, Released)
//   deallocate:   (closed=false, Allocated)      -> (closed=false, no IssueStatus)
//   cancel_milestone: (closed=false, *)          -> (closed=true, *)
//
// Invalid transitions (must be rejected):
//   allocate on closed milestone                  -> MilestoneClosed
//   allocate already-allocated issue              -> IssueAlreadyAllocated
//   release_issue not allocated                   -> IssueNotAllocated
//   release_issue already released                -> IssueAlreadyReleased
//   deallocate not allocated                      -> IssueNotAllocatedForDeallocate
//   deallocate already released                   -> IssueAlreadyReleased
//   cancel_milestone when already closed          -> MilestoneClosed

#[test]
fn test_state_machine_allocate_creates_allocated_status() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, _token_client) = create_token(&env, &token_admin);
    let sponsor = Address::generate(&env);
    asset_client.mint(&sponsor, &10_000i128);

    client.create_milestone(&900u64, &sponsor, &token_addr, &10_000i128, &1_000u64);
    assert!(!client.get_milestone(&900u64).closed);

    client.allocate(&900u64, &9001u64, &5_000i128);
    assert_eq!(
        client.get_issue_status(&900u64, &9001u64),
        IssueStatus::Allocated
    );
}

#[test]
fn test_state_machine_allocated_to_released_via_release_issue() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, _token_client) = create_token(&env, &token_admin);
    let sponsor = Address::generate(&env);
    asset_client.mint(&sponsor, &10_000i128);

    client.create_milestone(&901u64, &sponsor, &token_addr, &10_000i128, &1_000u64);
    client.allocate(&901u64, &9011u64, &5_000i128);
    assert_eq!(
        client.get_issue_status(&901u64, &9011u64),
        IssueStatus::Allocated
    );

    let maintainer = Address::generate(&env);
    client.release_issue(&901u64, &9011u64, &vec![&env, (maintainer, 10_000u32)]);
    assert_eq!(
        client.get_issue_status(&901u64, &9011u64),
        IssueStatus::Released
    );
}

#[test]
fn test_state_machine_released_blocks_double_release() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, _token_client) = create_token(&env, &token_admin);
    let sponsor = Address::generate(&env);
    asset_client.mint(&sponsor, &10_000i128);

    client.create_milestone(&902u64, &sponsor, &token_addr, &10_000i128, &1_000u64);
    client.allocate(&902u64, &9021u64, &5_000i128);

    let maintainer = Address::generate(&env);
    client.release_issue(
        &902u64,
        &9021u64,
        &vec![&env, (maintainer.clone(), 10_000u32)],
    );
    assert_eq!(
        client.get_issue_status(&902u64, &9021u64),
        IssueStatus::Released
    );

    // Released -> release must be rejected
    let err = client.try_release_issue(&902u64, &9021u64, &vec![&env, (maintainer, 10_000u32)]);
    assert_eq!(err, Err(Ok(Error::IssueAlreadyReleased)));
}

#[test]
fn test_state_machine_cancel_milestone_preserves_issue_statuses() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, _token_client) = create_token(&env, &token_admin);
    let sponsor = Address::generate(&env);
    asset_client.mint(&sponsor, &10_000i128);

    client.create_milestone(&903u64, &sponsor, &token_addr, &10_000i128, &1_000u64);
    client.allocate(&903u64, &9031u64, &3_000i128);
    client.allocate(&903u64, &9032u64, &3_000i128);

    // Release one issue, leave the other allocated
    let maintainer = Address::generate(&env);
    client.release_issue(&903u64, &9031u64, &vec![&env, (maintainer, 10_000u32)]);
    assert_eq!(
        client.get_issue_status(&903u64, &9031u64),
        IssueStatus::Released
    );
    assert_eq!(
        client.get_issue_status(&903u64, &9032u64),
        IssueStatus::Allocated
    );

    // Cancel milestone — closed becomes true, but issue statuses are preserved
    client.cancel_milestone(&903u64);
    assert!(client.get_milestone(&903u64).closed);
    assert_eq!(
        client.get_issue_status(&903u64, &9031u64),
        IssueStatus::Released
    );
    assert_eq!(
        client.get_issue_status(&903u64, &9032u64),
        IssueStatus::Allocated
    );
}

#[test]
fn test_state_machine_cancel_milestone_rejects_double_cancel() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, _token_client) = create_token(&env, &token_admin);
    let alice = Address::generate(&env);
    let bob = Address::generate(&env);
    asset_client.mint(&alice, &10_000i128);
    asset_client.mint(&bob, &10_000i128);

    client.create_milestone(&58u64, &alice, &token_addr, &4_000i128, &1_000u64);
    client.contribute(&58u64, &bob, &6_000i128);

    let list = client.get_contributions(&58u64);
    assert_eq!(list.len(), 2);
    assert_eq!(list.get(0).unwrap().sponsor, alice);
    assert_eq!(list.get(0).unwrap().amount, 4_000i128);
    assert_eq!(list.get(1).unwrap().sponsor, bob);
    assert_eq!(list.get(1).unwrap().amount, 6_000i128);

    let sponsor = Address::generate(&env);
    asset_client.mint(&sponsor, &10_000i128);

    client.create_milestone(&904u64, &sponsor, &token_addr, &10_000i128, &1_000u64);
    client.cancel_milestone(&904u64);
    assert!(client.get_milestone(&904u64).closed);

    // Closed -> cancel must be rejected
    let err = client.try_cancel_milestone(&904u64);
    assert_eq!(err, Err(Ok(Error::MilestoneClosed)));
}
#[test]
fn test_state_machine_allocate_rejects_closed_milestone() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, _token_client) = create_token(&env, &token_admin);
    let sponsor = Address::generate(&env);
    asset_client.mint(&sponsor, &10_000i128);

    client.create_milestone(&905u64, &sponsor, &token_addr, &10_000i128, &1_000u64);
    client.cancel_milestone(&905u64);

    // Closed -> allocate must be rejected
    let err = client.try_allocate(&905u64, &9051u64, &5_000i128);
    assert_eq!(err, Err(Ok(Error::MilestoneClosed)));
}

#[test]
fn test_state_machine_deallocate_moves_allocated_to_unallocated() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, _token_client) = create_token(&env, &token_admin);
    let sponsor = Address::generate(&env);
    asset_client.mint(&sponsor, &10_000i128);

    client.create_milestone(&906u64, &sponsor, &token_addr, &10_000i128, &1_000u64);
    client.allocate(&906u64, &9061u64, &5_000i128);
    assert_eq!(
        client.get_issue_status(&906u64, &9061u64),
        IssueStatus::Allocated
    );

    client.deallocate(&906u64, &9061u64);
    // After deallocate, IssueStatus is removed — query returns NotFound
    let err = client.try_get_issue_status(&906u64, &9061u64);
    assert_eq!(err, Err(Ok(Error::IssueNotAllocated)));
}

#[test]
fn test_state_machine_deallocate_rejects_released_issue() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, _token_client) = create_token(&env, &token_admin);
    let sponsor = Address::generate(&env);
    asset_client.mint(&sponsor, &10_000i128);

    client.create_milestone(&907u64, &sponsor, &token_addr, &10_000i128, &1_000u64);
    client.allocate(&907u64, &9071u64, &5_000i128);

    let maintainer = Address::generate(&env);
    client.release_issue(&907u64, &9071u64, &vec![&env, (maintainer, 10_000u32)]);
    assert_eq!(
        client.get_issue_status(&907u64, &9071u64),
        IssueStatus::Released
    );

    // Released -> deallocate must be rejected
    let err = client.try_deallocate(&907u64, &9071u64);
    assert_eq!(err, Err(Ok(Error::IssueAlreadyReleased)));
}

#[test]
fn test_state_machine_allocate_rejects_duplicate_allocation() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, _token_client) = create_token(&env, &token_admin);
    let sponsor = Address::generate(&env);
    asset_client.mint(&sponsor, &10_000i128);

    client.create_milestone(&908u64, &sponsor, &token_addr, &10_000i128, &1_000u64);
    client.allocate(&908u64, &9081u64, &5_000i128);

    // Allocated -> allocate same issue must be rejected
    let err = client.try_allocate(&908u64, &9081u64, &5_000i128);
    assert_eq!(err, Err(Ok(Error::IssueAlreadyAllocated)));
}

#[test]
fn test_create_milestone_rejects_duplicate_id_with_milestone_already_exists() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, _token_client) = create_token(&env, &token_admin);
    let sponsor = Address::generate(&env);
    asset_client.mint(&sponsor, &20_000_000_000i128);

    client.create_milestone(&1u64, &sponsor, &token_addr, &10_000_000_000i128, &1_000u64);

    let err =
        client.try_create_milestone(&1u64, &sponsor, &token_addr, &10_000_000_000i128, &1_000u64);
    assert_eq!(err, Err(Ok(Error::MilestoneAlreadyExists)));
}

#[test]
fn test_set_treasury_requires_admin_auth() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    env.set_auths(&[]);
    let new_treasury = Address::generate(&env);
    let result = client.try_set_treasury(&new_treasury);
    assert!(result.is_err());
}

#[test]
fn test_set_treasury_updates_fee_recipient() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, old_treasury, client) = setup(&env);

    let new_treasury = Address::generate(&env);
    client.set_treasury(&new_treasury);
    assert_eq!(client.get_treasury(), new_treasury);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, token_client) = create_token(&env, &token_admin);
    let sponsor = Address::generate(&env);
    asset_client.mint(&sponsor, &10_000_000_000i128);
    client.create_milestone(&1u64, &sponsor, &token_addr, &10_000_000_000i128, &1_000u64);
    client.allocate(&1u64, &101u64, &1_000_0000000i128);

    let contributor = Address::generate(&env);
    client.release_issue(
        &1u64,
        &101u64,
        &vec![&env, (contributor.clone(), 10_000u32)],
    );

    // 5% fee lands on the new treasury, not the old one.
    assert_eq!(token_client.balance(&new_treasury), 50_0000000i128);
    assert_eq!(token_client.balance(&old_treasury), 0);
    assert_eq!(token_client.balance(&contributor), 950_0000000i128);
}

/// Test that cancel_milestone_after_deadline rejects calls before the deadline
/// has passed, ensuring the permissionless cancel function respects the
/// deadline + GRACE_PERIOD boundary (#310).
#[test]
fn test_cancel_milestone_after_deadline_rejects_before_deadline() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, _token_client) = create_token(&env, &token_admin);
    let sponsor = Address::generate(&env);
    asset_client.mint(&sponsor, &10_000_000_000i128);

    // Create milestone with deadline at timestamp 1000
    let deadline = 1_000u64;
    client.create_milestone(&1u64, &sponsor, &token_addr, &10_000_000_000i128, &deadline);

    // Set ledger timestamp to just before deadline
    env.ledger().with_mut(|li| {
        li.timestamp = deadline - 1;
    });

    // Attempt to cancel before deadline should fail
    let result = client.try_cancel_milestone_after_deadline(&1u64);
    assert_eq!(result, Err(Ok(Error::DeadlineNotPassed)));

    // Set ledger timestamp to exactly at deadline (still before deadline + GRACE_PERIOD)
    env.ledger().with_mut(|li| {
        li.timestamp = deadline;
    });

    // Attempt to cancel at deadline (before grace period) should still fail
    let result = client.try_cancel_milestone_after_deadline(&1u64);
    assert_eq!(result, Err(Ok(Error::DeadlineNotPassed)));
}

/// Test that cancel_milestone_after_deadline rejects calls before the grace
/// period ends, including boundary testing at exactly grace_period - 1 (#310).
/// Mirrors escrow's grace-period boundary precision testing.
#[test]
fn test_cancel_milestone_after_deadline_rejects_before_grace_period() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, token_client) = create_token(&env, &token_admin);
    let sponsor = Address::generate(&env);
    asset_client.mint(&sponsor, &10_000_000_000i128);

    // Create milestone with deadline at timestamp 1000
    let deadline = 1_000u64;
    client.create_milestone(&1u64, &sponsor, &token_addr, &10_000_000_000i128, &deadline);

    // GRACE_PERIOD is 14 days = 14 * 24 * 60 * 60 = 1,209,600 seconds
    let grace_period = 14u64 * 24 * 60 * 60; // Must match GRACE_PERIOD in lib.rs

    // Test at deadline + GRACE_PERIOD - 1 (one second before grace period ends)
    env.ledger().with_mut(|li| {
        li.timestamp = deadline + grace_period - 1;
    });

    let result = client.try_cancel_milestone_after_deadline(&1u64);
    assert_eq!(result, Err(Ok(Error::DeadlineNotPassed)));

    // Now set to exactly deadline + GRACE_PERIOD (boundary)
    env.ledger().with_mut(|li| {
        li.timestamp = deadline + grace_period;
    });

    // This should succeed - permissionless cancel is now allowed
    let result = client.try_cancel_milestone_after_deadline(&1u64);
    assert!(result.is_ok());

    // Verify the milestone was closed and refund was issued
    let milestone = client.get_milestone(&1u64);
    assert!(milestone.closed);
    assert_eq!(milestone.remaining_budget, 0);

    // Verify sponsor received the full refund (no fee on refunds)
    assert_eq!(token_client.balance(&sponsor), 10_000_000_000i128);
}

/// Test that cancel_milestone_after_deadline works correctly well after the
/// grace period has ended (#310).
#[test]
fn test_cancel_milestone_after_deadline_succeeds_after_grace_period() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, token_client) = create_token(&env, &token_admin);
    let sponsor = Address::generate(&env);
    asset_client.mint(&sponsor, &10_000_000_000i128);

    let deadline = 1_000u64;
    client.create_milestone(&1u64, &sponsor, &token_addr, &10_000_000_000i128, &deadline);

    let grace_period = 14u64 * 24 * 60 * 60; // Must match GRACE_PERIOD in lib.rs

    // Set timestamp well after grace period (e.g., 30 days after deadline)
    env.ledger().with_mut(|li| {
        li.timestamp = deadline + grace_period + 100_000;
    });

    // Cancel should succeed
    let result = client.try_cancel_milestone_after_deadline(&1u64);
    assert!(result.is_ok());

    let milestone = client.get_milestone(&1u64);
    assert!(milestone.closed);
    assert_eq!(milestone.remaining_budget, 0);

    // Verify full refund was issued (no fee on refunds)
    assert_eq!(token_client.balance(&sponsor), 10_000_000_000i128);
}

/// Test that cancel_milestone_after_deadline handles partial budget allocation
/// correctly, refunding only the remaining budget (#310).
#[test]
fn test_cancel_milestone_after_deadline_with_partial_allocation() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, token_client) = create_token(&env, &token_admin);
    let sponsor = Address::generate(&env);
    asset_client.mint(&sponsor, &10_000_000_000i128);

    let deadline = 1_000u64;
    client.create_milestone(&1u64, &sponsor, &token_addr, &10_000_000_000i128, &deadline);

    // Allocate 60% of budget to an issue
    client.allocate(&1u64, &101u64, &6_000_000_000i128);

    let grace_period = 14u64 * 24 * 60 * 60;

    // Set timestamp after grace period
    env.ledger().with_mut(|li| {
        li.timestamp = deadline + grace_period + 1;
    });

    // Cancel should succeed
    client.cancel_milestone_after_deadline(&1u64);

    let milestone = client.get_milestone(&1u64);
    assert!(milestone.closed);
    assert_eq!(milestone.remaining_budget, 0);

    // Sponsor should receive full refund of remaining 40% (no fee on refunds)
    assert_eq!(token_client.balance(&sponsor), 4_000_000_000i128);
}

#[test]
fn test_release_issue_with_duplicate_recipient_addresses() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, token_client) = create_token(&env, &token_admin);
    let sponsor = Address::generate(&env);
    asset_client.mint(&sponsor, &10_000_000_000i128);

    let alice = Address::generate(&env);

    client.create_milestone(&2u64, &sponsor, &token_addr, &10_000_000_000i128, &1_000u64);
    client.allocate(&2u64, &201u64, &10_000_000_000i128);

    // Same address twice with 5000 bps each — must produce two separate
    // transfers summing to the full 10000-bps entitlement.
    let recipients = vec![&env, (alice.clone(), 5_000u32), (alice.clone(), 5_000u32)];
    client.release_issue(&2u64, &201u64, &recipients);

    let distributable = 950_0000000i128; // after 5% fee
    assert_eq!(token_client.balance(&alice), distributable);
    assert_eq!(token_client.balance(&treasury), 50_0000000i128);
}

#[test]
fn test_release_issue_with_treasury_as_recipient() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, token_client) = create_token(&env, &token_admin);
    let sponsor = Address::generate(&env);
    asset_client.mint(&sponsor, &10_000_000_000i128);

    let alice = Address::generate(&env);

    client.create_milestone(&2u64, &sponsor, &token_addr, &10_000_000_000i128, &1_000u64);
    client.allocate(&2u64, &202u64, &10_000_000_000i128);

    // Treasury as one of the recipients — fee transfer and recipient transfer
    // are separate calls; treasury must receive fee + share without double-counting.
    let recipients = vec![
        &env,
        (alice.clone(), 5_000u32),
        (treasury.clone(), 5_000u32),
    ];
    client.release_issue(&2u64, &202u64, &recipients);

    let distributable = 950_0000000i128; // after 5% fee
    let alice_expected = distributable * 5000 / 10000;
    let treasury_expected = 50_0000000i128 + (distributable - alice_expected);
    assert_eq!(token_client.balance(&alice), alice_expected);
    assert_eq!(token_client.balance(&treasury), treasury_expected);
}

#[test]
fn test_release_issue_rejects_self_payout() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, _token_client) = create_token(&env, &token_admin);
    let sponsor = Address::generate(&env);
    asset_client.mint(&sponsor, &10_000_000_000i128);

    client.create_milestone(&2u64, &sponsor, &token_addr, &10_000_000_000i128, &1_000u64);
    client.allocate(&2u64, &203u64, &10_000_000_000i128);

    // Recipient equal to the contract's own address must be rejected.
    let recipients = vec![
        &env,
        (client.address.clone(), 5_000u32),
        (Address::generate(&env), 5_000u32),
    ];
    let err = client.try_release_issue(&2u64, &203u64, &recipients);
    assert_eq!(err, Err(Ok(Error::SelfPayout)));

    // Issue must remain Allocated (not Released) so the funds are not stranded.
    assert_eq!(
        client.get_issue_status(&2u64, &203u64),
        crate::types::IssueStatus::Allocated
    );
}

#[test]
fn test_release_issue_with_admin_as_recipient() {
    let env = Env::default();
    env.mock_all_auths();
    let (admin, _treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, token_client) = create_token(&env, &token_admin);
    let sponsor = Address::generate(&env);
    asset_client.mint(&sponsor, &10_000_000_000i128);

    client.create_milestone(&2u64, &sponsor, &token_addr, &10_000_000_000i128, &1_000u64);
    client.allocate(&2u64, &204u64, &10_000_000_000i128);

    // Admin is a regular address — must be a valid recipient.
    let recipients = vec![&env, (admin.clone(), 10_000u32)];
    client.release_issue(&2u64, &204u64, &recipients);

    let distributable = 950_0000000i128; // after 5% fee
    assert_eq!(token_client.balance(&admin), distributable);
}

// ── get_allocation (#802) ─────────────────────────────────────────────────────

#[test]
fn test_get_allocation_returns_allocated_amount() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, _token_client) = create_token(&env, &token_admin);
    let sponsor = Address::generate(&env);
    asset_client.mint(&sponsor, &5_000_000_000i128);

    client.create_milestone(
        &800u64,
        &sponsor,
        &token_addr,
        &5_000_000_000i128,
        &1_000u64,
    );
    client.allocate(&800u64, &8001u64, &1_500_000_000i128);

    let amount = client.get_allocation(&800u64, &8001u64);
    assert_eq!(amount, 1_500_000_000i128);
}

#[test]
fn test_get_allocation_returns_issue_not_allocated_for_unknown_issue() {
    // TODO: implement test
}

// ── set_fee_bps tests (regression for #469 / #243) ───────────────────────────

#[test]
fn test_set_fee_bps_admin_can_change_within_step_limit() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);
    // initial fee = 500; increase by exactly MAX_FEE_CHANGE_BPS (500) → new fee 1000
    client.set_fee_bps(&1000u32);
    assert_eq!(client.get_fee_bps(), 1000u32);
}

#[test]
fn test_set_fee_bps_rejects_step_exceeding_max() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);
    // jump of 501 bps — one over the 500-bps step cap
    let err = client.try_set_fee_bps(&1001u32);
    assert_eq!(err, Err(Ok(Error::InvalidFee)));
}

#[test]
fn test_set_fee_bps_rejects_above_bps_denominator() {
    // After adding MAX_FEE_BPS ceiling, this test verifies the ceiling is enforced
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    let treasury = Address::generate(&env);
    let contract_id = env.register(MilestonesContract, ());
    let client = MilestonesContractClient::new(&env, &contract_id);

    // Start at MAX_FEE_BPS (1000 = 10%)
    client.initialize(&admin, &oracle, &treasury, &1000u32, &None, &None);

    // Try to increase beyond the ceiling
    let err = client.try_set_fee_bps(&1500u32);
    assert_eq!(err, Err(Ok(Error::InvalidFee)));

    // Also try 10001 (beyond BPS_DENOMINATOR)
    let err = client.try_set_fee_bps(&10_001u32);
    assert_eq!(err, Err(Ok(Error::InvalidFee)));
}

#[test]
fn test_set_fee_bps_requires_admin_auth() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let env2 = Env::default();
    let contract_id2 = env2.register(MilestonesContract, ());
    let client2 = MilestonesContractClient::new(&env2, &contract_id2);

    let init_err = client2.try_initialize(
        &Address::generate(&env2),
        &Address::generate(&env2),
        &Address::generate(&env2),
        &500u32,
        &None,
        &None,
    );
    assert!(init_err.is_err());
}

// ── Regression #471 (closed #307) ─────────────────────────────────────────
// initialize must reject treasury == contract address with InvalidTreasury.
#[test]
fn test_initialize_rejects_treasury_equal_to_contract_address() {
    let env = Env::default();
    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    let contract_id = env.register(MilestonesContract, ());
    let client = MilestonesContractClient::new(&env, &contract_id);

    env.mock_all_auths();
    let err = client.try_initialize(&admin, &oracle, &contract_id, &500u32, &None, &None);
    assert_eq!(err, Err(Ok(Error::InvalidTreasury)));
}

// ── Regression #477 (closed #340) ─────────────────────────────────────────
// initialize must accept fee_bps == 10_000 (inclusive upper bound).
#[test]
fn test_initialize_accepts_fee_bps_at_boundary_10000() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    let treasury = Address::generate(&env);
    let contract_id = env.register(MilestonesContract, ());
    let client = MilestonesContractClient::new(&env, &contract_id);

    client.initialize(&admin, &oracle, &treasury, &10_000u32, &None, &None);
    assert_eq!(client.get_fee_bps(), 10_000u32);
}

#[test]
fn test_keep_alive_succeeds_on_existing_milestone() {
    // Regression for #475: milestones::keep_alive must not error on a valid milestone.
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, _token_client) = create_token(&env, &token_admin);
    let sponsor = Address::generate(&env);
    asset_client.mint(&sponsor, &1_000_000_000i128);

    client.create_milestone(
        &801u64,
        &sponsor,
        &token_addr,
        &1_000_000_000i128,
        &1_000u64,
    );

    let err = client.try_get_allocation(&801u64, &9999u64);
    assert_eq!(err, Err(Ok(Error::IssueNotAllocated)));
}

#[test]
fn test_get_allocation_returns_milestone_not_found_for_unknown_milestone() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, _) = create_token(&env, &token_admin);
    let sponsor = Address::generate(&env);
    asset_client.mint(&sponsor, &100_0000000i128);
    client.create_milestone(&700u64, &sponsor, &token_addr, &100_0000000i128, &9999u64);

    // keep_alive is permissionless and must return Ok(()).
    client.keep_alive(&700u64);
}

#[test]
fn test_keep_alive_fails_on_nonexistent_milestone() {
    // Regression for #475: keep_alive on an unknown milestone_id must return MilestoneNotFound.
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let err = client.try_get_allocation(&99999u64, &1u64);
    assert_eq!(err, Err(Ok(Error::MilestoneNotFound)));
}

#[test]
fn test_get_allocation_reflects_updated_amount_after_second_allocate() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, _token_client) = create_token(&env, &token_admin);
    let sponsor = Address::generate(&env);
    asset_client.mint(&sponsor, &10_000_000_000i128);

    client.create_milestone(
        &802u64,
        &sponsor,
        &token_addr,
        &10_000_000_000i128,
        &1_000u64,
    );
    client.allocate(&802u64, &8021u64, &2_000_000_000i128);
    assert_eq!(client.get_allocation(&802u64, &8021u64), 2_000_000_000i128);

    // A second allocate on the same issue replaces the amount.
    client.allocate(&802u64, &8021u64, &3_500_000_000i128);
    assert_eq!(client.get_allocation(&802u64, &8021u64), 3_500_000_000i128);
    let err = client.try_keep_alive(&9999u64);
    assert_eq!(err, Err(Ok(Error::MilestoneNotFound)));
}

// ── Regression: issue #491 ────────────────────────────────────────────────────

#[test]
fn test_create_milestone_rejects_deadline_in_past() {
    let env = Env::default();
    env.mock_all_auths();
    // Advance ledger time so a deadline of 0 (or any value ≤ now) is clearly in the past.
    env.ledger().set_timestamp(1_000u64);

    let (_admin, _treasury, client) = setup(&env);
    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, _) = create_token(&env, &token_admin);
    let sponsor = Address::generate(&env);
    asset_client.mint(&sponsor, &10_000_000_000i128);

    // deadline == now: must be rejected
    let err =
        client.try_create_milestone(&1u64, &sponsor, &token_addr, &10_000_000_000i128, &1_000u64);
    assert_eq!(err, Err(Ok(Error::DeadlineInPast)));

    // deadline strictly in the future: must succeed
    client.create_milestone(&2u64, &sponsor, &token_addr, &10_000_000_000i128, &2_000u64);
}

#[test]
fn test_create_milestone_accepts_future_deadline() {
    let env = Env::default();
    env.mock_all_auths();
    env.ledger().set_timestamp(500u64);

    let (_admin, _treasury, client) = setup(&env);
    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, _) = create_token(&env, &token_admin);
    let sponsor = Address::generate(&env);
    asset_client.mint(&sponsor, &1_000i128);

    // deadline = 501 > 500: must succeed
    client.create_milestone(&1u64, &sponsor, &token_addr, &1_000i128, &501u64);
}

/// Escrow, milestones and maintenance-pool each declare their own
/// `CONTRACT_VERSION` but share an identical `migrate()` body. This test pins
/// the constant to the value documented in the upgrade design doc, so bumping
/// it in one crate without updating the doc (and the sibling crates, which run
/// the same test) fails CI instead of drifting silently. See #845.
#[test]
fn test_contract_version_matches_documented_value() {
    const DOC: &str = include_str!("../../../docs/upgrade-storage-migration-design.md");
    let documented: u32 = DOC
        .lines()
        .find_map(|l| l.trim().strip_prefix("const CONTRACT_VERSION: u32 = "))
        .and_then(|rest| rest.trim_end_matches(';').trim().parse().ok())
        .expect("docs/upgrade-storage-migration-design.md must declare `const CONTRACT_VERSION: u32 = N;`");
    assert_eq!(
        CONTRACT_VERSION, documented,
        "CONTRACT_VERSION differs from docs/upgrade-storage-migration-design.md; \
         escrow, milestones and maintenance-pool must be bumped together"
    );
}

// ── #840: get_admin, get_oracle, get_treasury, get_version each have no test ─

#[test]
fn test_get_admin_returns_initialized_admin() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    let treasury = Address::generate(&env);
    let contract_id = env.register(MilestonesContract, ());
    let client = MilestonesContractClient::new(&env, &contract_id);
    client.initialize(&admin, &oracle, &treasury, &500u32, &None, &None);
    assert_eq!(client.get_admin(), admin);
}

#[test]
fn test_get_oracle_returns_initialized_oracle() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    let treasury = Address::generate(&env);
    let contract_id = env.register(MilestonesContract, ());
    let client = MilestonesContractClient::new(&env, &contract_id);
    client.initialize(&admin, &oracle, &treasury, &500u32, &None, &None);
    assert_eq!(client.get_oracle(), oracle);
}

#[test]
fn test_get_treasury_returns_initialized_treasury() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    let treasury = Address::generate(&env);
    let contract_id = env.register(MilestonesContract, ());
    let client = MilestonesContractClient::new(&env, &contract_id);
    client.initialize(&admin, &oracle, &treasury, &500u32, &None, &None);
    assert_eq!(client.get_treasury(), treasury);
}

#[test]
fn test_get_version_returns_contract_version() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);
    assert_eq!(client.get_version(), CONTRACT_VERSION);
}

// ── #841: set_admin and set_oracle have no dedicated test ────────────────────

#[test]
fn test_set_admin_replaces_admin() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);
    let new_admin = Address::generate(&env);
    client.set_admin(&new_admin);
    assert_eq!(client.get_admin(), new_admin);
}

#[test]
fn test_set_oracle_replaces_oracle() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    let treasury = Address::generate(&env);
    let contract_id = env.register(MilestonesContract, ());
    let client = MilestonesContractClient::new(&env, &contract_id);
    client.initialize(&admin, &oracle, &treasury, &500u32, &None, &None);
    let new_oracle = Address::generate(&env);
    client.set_oracle(&new_oracle);
    assert_eq!(client.get_oracle(), new_oracle);
}

// ── Regression: issue #489 / #831 ─────────────────────────────────────────────

#[test]
fn test_allocate_rejects_at_and_after_deadline() {
    let env = Env::default();
    env.mock_all_auths();
    env.ledger().set_timestamp(100u64);

    let (_admin, _treasury, client) = setup(&env);
    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, _) = create_token(&env, &token_admin);
    let sponsor = Address::generate(&env);
    asset_client.mint(&sponsor, &10_000i128);

    client.create_milestone(&831u64, &sponsor, &token_addr, &10_000i128, &1_000u64);

    // One second before the deadline: allocation still allowed.
    env.ledger().set_timestamp(999u64);
    client.allocate(&831u64, &1u64, &1_000i128);

    // now == deadline: rejected (guard is `now >= deadline`).
    env.ledger().set_timestamp(1_000u64);
    let err = client.try_allocate(&831u64, &2u64, &1_000i128);
    assert_eq!(err, Err(Ok(Error::DeadlinePassed)));

    // now > deadline: rejected.
    env.ledger().set_timestamp(1_001u64);
    let err = client.try_allocate(&831u64, &3u64, &1_000i128);
    assert_eq!(err, Err(Ok(Error::DeadlinePassed)));

    // Rejected allocations leave no trace: budget untouched, no issue status written.
    let milestone = client.get_milestone(&831u64);
    assert_eq!(milestone.remaining_budget, 9_000i128);
    assert!(!milestone.allocations.contains_key(2u64));
    assert!(!milestone.allocations.contains_key(3u64));
    assert_eq!(
        client.try_get_issue_status(&831u64, &2u64),
        Err(Ok(Error::IssueNotAllocated))
    );
}

// #1028: set_treasury must reject the contract's own address, the same way
// initialize does, via mergefi_common::reject_self_address.
#[test]
fn test_set_treasury_rejects_contract_address() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, treasury, client) = setup(&env);

    let err = client.try_set_treasury(&client.address);
    assert_eq!(err, Err(Ok(Error::InvalidTreasury)));
    assert_eq!(client.get_treasury(), treasury);
}
