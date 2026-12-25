#![cfg(test)]

use super::*;
use crate::events::*;
use mergefi_test_utils::{assert_event, create_token, native_wasm_hash, Actors};
use soroban_sdk::{
    testutils::{storage::Persistent as _, Address as _, Ledger as _},
    vec, Address, Env,
};

fn setup(env: &Env) -> (Address, Address, MaintenancePoolContractClient<'_>) {
    let Actors {
        admin,
        oracle,
        treasury,
    } = Actors::generate(env);
    let contract_id = env.register(MaintenancePoolContract, ());
    let client = MaintenancePoolContractClient::new(env, &contract_id);
    client.initialize(&admin, &oracle, &treasury, &1_000u32, &None); // 10% fee
    (admin, treasury, client)
}

fn deposit_ttl(env: &Env, contract_id: &Address, pool_id: u64, index: u32) -> u32 {
    env.as_contract(contract_id, || {
        env.storage()
            .persistent()
            .get_ttl(&DataKey::Deposit(pool_id, index))
    })
}

#[test]
fn test_pool_lifecycle_and_admin_events() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    let treasury = Address::generate(&env);
    let recovery = Address::generate(&env);
    let contract_id = env.register(MaintenancePoolContract, ());
    let client = MaintenancePoolContractClient::new(&env, &contract_id);
    client.initialize(
        &admin,
        &oracle,
        &treasury,
        &1_000u32,
        &Some(recovery.clone()),
    );
    assert_event(
        &env,
        &contract_id,
        ContractInitialized {
            admin: admin.clone(),
            oracle: oracle.clone(),
            treasury: treasury.clone(),
            fee_bps: 1_000,
            recovery: Some(recovery.clone()),
        },
    );

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, token_client) = create_token(&env, &token_admin);
    let sponsor_a = Address::generate(&env);
    let sponsor_b = Address::generate(&env);
    asset_client.mint(&sponsor_a, &2_000i128);
    asset_client.mint(&sponsor_b, &1_000i128);

    client.create_pool(&445u64, &sponsor_a, &token_addr);
    client.deposit(&445u64, &sponsor_a, &token_addr, &1_000i128);
    assert_event(
        &env,
        &contract_id,
        PoolDeposited {
            pool_id: 445,
            sponsor: sponsor_a.clone(),
            token: token_addr.clone(),
            amount: 1_000,
            balance: 1_000,
        },
    );
    client.deposit(&445u64, &sponsor_b, &token_addr, &1_000i128);

    let recipient = Address::generate(&env);
    client.withdraw(
        &445u64,
        &vec![&env, (recipient.clone(), 10_000u32)],
        &1_000i128,
    );
    assert_event(
        &env,
        &contract_id,
        PoolPaidTo {
            pool_id: 445,
            recipient: treasury.clone(),
            amount: 100,
        },
    );
    assert_event(
        &env,
        &contract_id,
        PoolPaidTo {
            pool_id: 445,
            recipient,
            amount: 900,
        },
    );
    assert_event(
        &env,
        &contract_id,
        PoolWithdrawn {
            pool_id: 445,
            amount: 1_000,
            fee: 100,
            treasury: treasury.clone(),
        },
    );

    env.ledger().set_timestamp(INACTIVITY_WINDOW);
    client.reclaim_deposit(&445u64, &0u32, &sponsor_a);
    assert_event(
        &env,
        &contract_id,
        DepositReclaimed {
            pool_id: 445,
            sponsor: sponsor_a.clone(),
            deposit_index: 0,
            amount: 500,
        },
    );
    token_client.transfer(&sponsor_a, &contract_id, &17i128);
    assert_eq!(client.sweep(&445u64, &token_addr, &sponsor_b), 17);
    assert_event(
        &env,
        &contract_id,
        PoolSwept {
            pool_id: 445,
            recipient: sponsor_b.clone(),
            token: token_addr.clone(),
            amount: 17,
        },
    );
    client.keep_alive(&445u64);
    assert_event(&env, &contract_id, PoolKeptAlive { pool_id: 445 });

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

    let wasm_hash = native_wasm_hash(&env);
    client.upgrade(&wasm_hash);
    assert_event(
        &env,
        &contract_id,
        ContractUpgraded {
            admin: recovered_admin,
            wasm_hash,
            version: CONTRACT_VERSION,
        },
    );
}

#[test]
fn test_get_admin_treasury_fee_bps() {
    let env = Env::default();
    env.mock_all_auths();
    let (admin, treasury, client) = setup(&env);

    assert_eq!(client.get_admin(), admin);
    assert_eq!(client.get_treasury(), treasury);
    assert_eq!(client.get_fee_bps(), 1_000u32);
    assert_eq!(client.get_version(), CONTRACT_VERSION);
    assert_eq!(client.get_bps_denominator(), BPS_DENOMINATOR);
    assert_eq!(client.get_max_deposits(), MAX_DEPOSITS);
    assert_eq!(client.get_inactivity_window(), INACTIVITY_WINDOW);
}

#[test]
fn test_get_admin_treasury_fee_bps_before_initialize() {
    let env = Env::default();
    let contract_id = env.register(MaintenancePoolContract, ());
    let client = MaintenancePoolContractClient::new(&env, &contract_id);

    assert_eq!(client.try_get_admin(), Err(Ok(Error::NotInitialized)));
    assert_eq!(client.try_get_treasury(), Err(Ok(Error::NotInitialized)));
    assert_eq!(client.try_get_fee_bps(), Err(Ok(Error::NotInitialized)));
}

// ── Issue #964: create_pool must reject a duplicate pool_id ──────────────────

#[test]
fn test_create_pool_rejects_duplicate_pool_id() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let creator = Address::generate(&env);
    let token_admin = Address::generate(&env);
    let (token_addr, _asset_client, _token_client) = create_token(&env, &token_admin);

    client.create_pool(&950u64, &creator, &token_addr);

    // A second create_pool call with the same pool_id must be rejected.
    let err = client.try_create_pool(&950u64, &creator, &token_addr);
    assert_eq!(err, Err(Ok(Error::PoolAlreadyExists)));
}

// ── Issue #978: get_pool_created_at must match the pool's creation time ──────

#[test]
fn test_get_pool_created_at_matches_creation_time() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    env.ledger().set_timestamp(12_345);

    let creator = Address::generate(&env);
    let token_admin = Address::generate(&env);
    let (token_addr, _asset_client, _token_client) = create_token(&env, &token_admin);

    client.create_pool(&951u64, &creator, &token_addr);

    assert_eq!(client.get_pool_created_at(&951u64), 12_345);
    assert_eq!(client.get_pool(&951u64).created_at, 12_345);
}

#[test]
fn test_get_pool_and_withdraw_reject_nonexistent_pool() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);
    let maintainer = Address::generate(&env);

    let get_err = client.try_get_pool(&404u64);
    assert_eq!(get_err, Err(Ok(Error::PoolNotFound)));

    let recipients = vec![&env, (maintainer.clone(), 10_000u32)];
    let withdraw_err = client.try_withdraw(&404u64, &recipients, &1i128);
    assert_eq!(withdraw_err, Err(Ok(Error::PoolNotFound)));
}

#[test]
fn test_deposit_accumulates_balance_and_history() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, _token_client) = create_token(&env, &token_admin);
    let sponsor_a = Address::generate(&env);
    let sponsor_b = Address::generate(&env);
    asset_client.mint(&sponsor_a, &500_0000000i128);
    asset_client.mint(&sponsor_b, &300_0000000i128);

    client.create_pool(&1u64, &sponsor_a, &token_addr);
    client.deposit(&1u64, &sponsor_a, &token_addr, &500_0000000i128);
    client.deposit(&1u64, &sponsor_b, &token_addr, &300_0000000i128);

    let pool = client.get_pool(&1u64);
    assert_eq!(pool.balance, 800_0000000i128);
    assert_eq!(pool.total_deposited, 800_0000000i128);
    assert_eq!(pool.deposit_count, 2);

    let d0 = client.get_deposit(&1u64, &0u32);
    assert_eq!(d0.sponsor, sponsor_a);
    assert_eq!(d0.amount, 500_0000000i128);
    let d1 = client.get_deposit(&1u64, &1u32);
    assert_eq!(d1.sponsor, sponsor_b);
    assert_eq!(d1.amount, 300_0000000i128);
}

#[test]
fn test_withdraw_deducts_fee_and_balance() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, token_client) = create_token(&env, &token_admin);
    let sponsor = Address::generate(&env);
    asset_client.mint(&sponsor, &10_000_000_000i128);
    client.create_pool(&2u64, &sponsor, &token_addr);
    client.deposit(&2u64, &sponsor, &token_addr, &10_000_000_000i128);

    let maintainer = Address::generate(&env);
    client.withdraw(
        &2u64,
        &vec![&env, (maintainer.clone(), 10_000u32)],
        &200_0000000i128,
    );

    // 10% fee -> 20_0000000 to treasury, 180_0000000 to maintainer.
    assert_eq!(token_client.balance(&maintainer), 180_0000000i128);
    assert_eq!(token_client.balance(&treasury), 20_0000000i128);

    let pool = client.get_pool(&2u64);
    assert_eq!(pool.balance, 800_0000000i128);
    assert_eq!(pool.total_withdrawn, 200_0000000i128);
}

#[test]
fn test_withdraw_with_zero_fee_pays_full_amount() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    let treasury = Address::generate(&env);
    let contract_id = env.register(MaintenancePoolContract, ());
    let client = MaintenancePoolContractClient::new(&env, &contract_id);
    client.initialize(&admin, &oracle, &treasury, &0u32, &None);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, token_client) = create_token(&env, &token_admin);
    let sponsor = Address::generate(&env);
    asset_client.mint(&sponsor, &10_000_000_000i128);
    client.create_pool(&2u64, &sponsor, &token_addr);
    client.deposit(&2u64, &sponsor, &token_addr, &10_000_000_000i128);

    let maintainer = Address::generate(&env);
    client.withdraw(
        &2u64,
        &vec![&env, (maintainer.clone(), 10_000u32)],
        &200_0000000i128,
    );

    assert_eq!(token_client.balance(&maintainer), 200_0000000i128);
    assert_eq!(token_client.balance(&treasury), 0i128);

    let pool = client.get_pool(&2u64);
    assert_eq!(pool.balance, 800_0000000i128);
    assert_eq!(pool.total_withdrawn, 200_0000000i128);
}

#[test]
fn test_deposit_rejects_invalid_amount() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, _asset_client, _token_client) = create_token(&env, &token_admin);
    let sponsor = Address::generate(&env);

    let err = client.try_deposit(&4u64, &sponsor, &token_addr, &0i128);
    assert_eq!(err, Err(Ok(Error::InvalidAmount)));
    let err = client.try_deposit(&4u64, &sponsor, &token_addr, &-1i128);
    assert_eq!(err, Err(Ok(Error::InvalidAmount)));
}

#[test]
fn test_withdraw_rejects_invalid_amount() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, _token_client) = create_token(&env, &token_admin);
    let sponsor = Address::generate(&env);
    asset_client.mint(&sponsor, &100_0000000i128);
    client.create_pool(&5u64, &sponsor, &token_addr);
    client.deposit(&5u64, &sponsor, &token_addr, &100_0000000i128);

    let maintainer = Address::generate(&env);
    let recipients = vec![&env, (maintainer.clone(), 10_000u32)];
    let err = client.try_withdraw(&5u64, &recipients, &0i128);
    assert_eq!(err, Err(Ok(Error::InvalidAmount)));
    let err = client.try_withdraw(&5u64, &recipients, &-1i128);
    assert_eq!(err, Err(Ok(Error::InvalidAmount)));
}

#[test]
fn test_withdraw_rejects_insufficient_balance() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, _token_client) = create_token(&env, &token_admin);
    let sponsor = Address::generate(&env);
    asset_client.mint(&sponsor, &100_0000000i128);
    client.create_pool(&3u64, &sponsor, &token_addr);
    client.deposit(&3u64, &sponsor, &token_addr, &100_0000000i128);

    let maintainer = Address::generate(&env);
    let recipients = vec![&env, (maintainer.clone(), 10_000u32)];
    let err = client.try_withdraw(&3u64, &recipients, &200_0000000i128);
    assert_eq!(err, Err(Ok(Error::InsufficientBalance)));
}

#[test]
fn test_deposit_rejects_token_mismatch() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, _t1) = create_token(&env, &token_admin);
    let (other_token_addr, other_asset_client, _t2) = create_token(&env, &token_admin);

    let sponsor = Address::generate(&env);
    asset_client.mint(&sponsor, &100_0000000i128);
    other_asset_client.mint(&sponsor, &100_0000000i128);

    client.create_pool(&4u64, &sponsor, &token_addr);
    client.deposit(&4u64, &sponsor, &token_addr, &50_0000000i128);
    let err = client.try_deposit(&4u64, &sponsor, &other_token_addr, &50_0000000i128);
    assert_eq!(err, Err(Ok(Error::TokenMismatch)));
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
    let contract_id = env.register(MaintenancePoolContract, ());
    let client = MaintenancePoolContractClient::new(&env, &contract_id);

    let result = client.try_initialize(&admin, &oracle, &treasury, &1_000u32, &None);
    assert!(result.is_err());
}

#[test]
fn test_deposit_requires_sponsor_auth() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, _token_client) = create_token(&env, &token_admin);
    let sponsor = Address::generate(&env);
    asset_client.mint(&sponsor, &100_0000000i128);

    env.set_auths(&[]);
    let result = client.try_deposit(&5u64, &sponsor, &token_addr, &50_0000000i128);
    assert!(result.is_err());
}

#[test]
fn test_withdraw_requires_admin_auth() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, _token_client) = create_token(&env, &token_admin);
    let sponsor = Address::generate(&env);
    asset_client.mint(&sponsor, &100_0000000i128);
    client.create_pool(&6u64, &sponsor, &token_addr);
    client.deposit(&6u64, &sponsor, &token_addr, &100_0000000i128);

    env.set_auths(&[]);
    let maintainer = Address::generate(&env);
    let recipients = vec![&env, (maintainer.clone(), 10_000u32)];
    let result = client.try_withdraw(&6u64, &recipients, &50_0000000i128);
    assert!(result.is_err());
}

#[test]
fn test_initialize_rejects_double_init() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    let treasury = Address::generate(&env);
    let contract_id = env.register(MaintenancePoolContract, ());
    let client = MaintenancePoolContractClient::new(&env, &contract_id);

    // First initialization succeeds
    client.initialize(&admin, &oracle, &treasury, &1_000u32, &None);

    // Second initialization should fail with AlreadyInitialized
    let new_oracle = Address::generate(&env);
    let result = client.try_initialize(&admin, &new_oracle, &treasury, &1_000u32, &None);
    assert_eq!(result, Err(Ok(Error::AlreadyInitialized)));
}

#[test]
fn test_initialize_rejects_invalid_fee() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    let treasury = Address::generate(&env);
    let contract_id = env.register(MaintenancePoolContract, ());
    let client = MaintenancePoolContractClient::new(&env, &contract_id);

    // fee_bps > 10000 should fail with InvalidFee
    let result = client.try_initialize(&admin, &oracle, &treasury, &10_001u32, &None);
    assert_eq!(result, Err(Ok(Error::InvalidFee)));
}

// ---------------------------------------------------------------------------
// Withdrawal boundary, ledger consistency, and multi-sponsor history (#56/#11)
// ---------------------------------------------------------------------------

#[test]
fn test_withdraw_exact_balance_boundary() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, _token_client) = create_token(&env, &token_admin);
    let sponsor = Address::generate(&env);
    asset_client.mint(&sponsor, &500_0000000i128);
    client.create_pool(&7u64, &sponsor, &token_addr);
    client.deposit(&7u64, &sponsor, &token_addr, &500_0000000i128);

    let maintainer = Address::generate(&env);
    let recipients = vec![&env, (maintainer.clone(), 10_000u32)];

    // One more than the exact balance must be rejected.
    let err = client.try_withdraw(&7u64, &recipients, &500_0000001i128);
    assert_eq!(err, Err(Ok(Error::InsufficientBalance)));

    // Exactly the pool's balance must succeed and drain it to zero.
    client.withdraw(&7u64, &recipients, &500_0000000i128);
    let pool = client.get_pool(&7u64);
    assert_eq!(pool.balance, 0i128);
    assert_eq!(pool.total_withdrawn, 500_0000000i128);
}

#[test]
fn test_interleaved_deposit_withdraw_consistency() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, _token_client) = create_token(&env, &token_admin);
    let sponsor = Address::generate(&env);
    let maintainer = Address::generate(&env);
    asset_client.mint(&sponsor, &18_000_000_000i128);
    client.create_pool(&8u64, &sponsor, &token_addr);

    let mut total_deposited = 0i128;
    let mut total_withdrawn = 0i128;

    for (deposit_amt, withdraw_amt) in [
        (10_000_000_000i128, 2_000_000_000i128),
        (5_000_000_000i128, 1_000_000_000i128),
        (3_000_000_000i128, 0i128),
    ] {
        client.deposit(&8u64, &sponsor, &token_addr, &deposit_amt);
        total_deposited += deposit_amt;

        let pool = client.get_pool(&8u64);
        assert_eq!(pool.total_deposited, total_deposited);
        assert_eq!(pool.balance, total_deposited - total_withdrawn);

        if withdraw_amt > 0 {
            client.withdraw(
                &8u64,
                &vec![&env, (maintainer.clone(), 10_000u32)],
                &withdraw_amt,
            );
            total_withdrawn += withdraw_amt;

            let pool = client.get_pool(&8u64);
            assert_eq!(pool.total_withdrawn, total_withdrawn);
            assert_eq!(pool.balance, total_deposited - total_withdrawn);
        }
    }

    let pool = client.get_pool(&8u64);
    assert_eq!(pool.total_deposited, 18_000_000_000i128);
    assert_eq!(pool.total_withdrawn, 3_000_000_000i128);
    assert_eq!(pool.balance, 15_000_000_000i128);
}

#[test]
fn test_multiple_sponsors_deposit_history() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, _token_client) = create_token(&env, &token_admin);
    let sponsor_a = Address::generate(&env);
    let sponsor_b = Address::generate(&env);
    let sponsor_c = Address::generate(&env);
    asset_client.mint(&sponsor_a, &100_0000000i128);
    asset_client.mint(&sponsor_b, &200_0000000i128);
    asset_client.mint(&sponsor_c, &300_0000000i128);

    client.create_pool(&9u64, &sponsor_a, &token_addr);
    client.deposit(&9u64, &sponsor_a, &token_addr, &100_0000000i128);
    client.deposit(&9u64, &sponsor_b, &token_addr, &200_0000000i128);
    client.deposit(&9u64, &sponsor_c, &token_addr, &300_0000000i128);

    let pool = client.get_pool(&9u64);
    assert_eq!(pool.deposit_count, 3);
    assert_eq!(pool.total_deposited, 600_0000000i128);
    assert_eq!(pool.balance, 600_0000000i128);

    let expected = [
        (sponsor_a, 100_0000000i128),
        (sponsor_b, 200_0000000i128),
        (sponsor_c, 300_0000000i128),
    ];
    for (index, (sponsor, amount)) in expected.into_iter().enumerate() {
        let deposit = client.get_deposit(&9u64, &(index as u32));
        assert_eq!(deposit.sponsor, sponsor);
        assert_eq!(deposit.amount, amount);
    }
}

#[test]
fn test_direct_transfer_creates_unrecoverable_surplus_before_sweep() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, token_client) = create_token(&env, &token_admin);
    let sponsor = Address::generate(&env);
    let _maintainer = Address::generate(&env);
    let contract_addr = client.address.clone();

    // Mint tokens to sponsor
    asset_client.mint(&sponsor, &1000_0000000i128);

    // Deposit via the normal deposit function
    client.create_pool(&1u64, &sponsor, &token_addr);
    client.deposit(&1u64, &sponsor, &token_addr, &500_0000000i128);

    // Directly transfer 200 tokens to the contract (simulating direct transfer)
    token_client.transfer(&sponsor, &contract_addr, &200_0000000i128);

    // Pool balance is still 500, not accounting for the direct transfer
    let pool = client.get_pool(&1u64);
    assert_eq!(pool.balance, 500_0000000i128);

    // Contract's actual token balance should be 700
    let contract_balance = token_client.balance(&contract_addr);
    assert_eq!(contract_balance, 700_0000000i128);

    // Before sweep, there's no way to recover the surplus 200
    // Now the sweep should be able to recover it
}

#[test]
fn test_sweep_recovers_surplus_after_direct_transfer() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, token_client) = create_token(&env, &token_admin);
    let sponsor = Address::generate(&env);
    let contract_addr = client.address.clone();

    // Mint tokens to sponsor
    asset_client.mint(&sponsor, &1000_0000000i128);

    // Deposit via the normal deposit function
    client.create_pool(&1u64, &sponsor, &token_addr);
    client.deposit(&1u64, &sponsor, &token_addr, &500_0000000i128);

    // Directly transfer 200 tokens to the contract (simulating stray transfer)
    token_client.transfer(&sponsor, &contract_addr, &200_0000000i128);

    // Verify before state
    let pool_before = client.get_pool(&1u64);
    assert_eq!(pool_before.balance, 500_0000000i128);
    let contract_balance_before = token_client.balance(&contract_addr);
    assert_eq!(contract_balance_before, 700_0000000i128);
    let treasury_balance_before = token_client.balance(&treasury);

    // Execute sweep
    let swept_amount = client.sweep(&1u64, &token_addr, &treasury);
    assert_eq!(swept_amount, 200_0000000i128);

    // Verify after state: pool balance unchanged
    let pool_after = client.get_pool(&1u64);
    assert_eq!(pool_after.balance, 500_0000000i128);

    // Contract balance should be reduced by swept amount
    let contract_balance_after = token_client.balance(&contract_addr);
    assert_eq!(contract_balance_after, 500_0000000i128);

    // Treasury should have received the swept amount
    let treasury_balance_after = token_client.balance(&treasury);
    assert_eq!(
        treasury_balance_after,
        treasury_balance_before + 200_0000000i128
    );
}

#[test]
fn test_sweep_cannot_remove_owed_balances() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, token_client) = create_token(&env, &token_admin);
    let sponsor = Address::generate(&env);
    let maintainer = Address::generate(&env);
    let contract_addr = client.address.clone();

    // Mint tokens to sponsor
    asset_client.mint(&sponsor, &1000_0000000i128);

    // Deposit 500 tokens into pool
    client.create_pool(&1u64, &sponsor, &token_addr);
    client.deposit(&1u64, &sponsor, &token_addr, &500_0000000i128);

    // Add extra 200 via direct transfer (surplus)
    token_client.transfer(&sponsor, &contract_addr, &200_0000000i128);

    // Verify state before sweep
    let pool = client.get_pool(&1u64);
    assert_eq!(pool.balance, 500_0000000i128);
    let contract_balance = token_client.balance(&contract_addr);
    assert_eq!(contract_balance, 700_0000000i128);

    // Sweep should only remove the 200 surplus
    let swept_amount = client.sweep(&1u64, &token_addr, &treasury);
    assert_eq!(swept_amount, 200_0000000i128);

    // Pool balance should still be intact (500)
    let pool_after = client.get_pool(&1u64);
    assert_eq!(pool_after.balance, 500_0000000i128);

    // Withdrawal should still work for the full pool balance
    let maintainer_balance_before = token_client.balance(&maintainer);
    client.withdraw(
        &1u64,
        &vec![&env, (maintainer.clone(), 10_000u32)],
        &100_0000000i128,
    ); // 10% fee = 10, payout = 90
    let maintainer_balance_after = token_client.balance(&maintainer);

    // Maintainer should receive (100 - 10% fee) = 90
    let expected_payout = 90_0000000i128;
    assert_eq!(
        maintainer_balance_after,
        maintainer_balance_before + expected_payout
    );

    // Pool balance should be reduced by withdrawn amount
    let pool_final = client.get_pool(&1u64);
    assert_eq!(pool_final.balance, 400_0000000i128);
}

#[test]
fn test_sweep_with_zero_surplus_returns_zero() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, _token_client) = create_token(&env, &token_admin);
    let sponsor = Address::generate(&env);

    // Mint and deposit exactly
    asset_client.mint(&sponsor, &500_0000000i128);
    client.create_pool(&1u64, &sponsor, &token_addr);
    client.deposit(&1u64, &sponsor, &token_addr, &500_0000000i128);

    // Sweep should find no surplus (actual balance == pool balance)
    let swept_amount = client.sweep(&1u64, &token_addr, &treasury);
    assert_eq!(swept_amount, 0i128);

    // Pool state should be unchanged
    let pool = client.get_pool(&1u64);
    assert_eq!(pool.balance, 500_0000000i128);
}

#[test]
fn test_sweep_only_admin_authorized() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, _token_client) = create_token(&env, &token_admin);
    let sponsor = Address::generate(&env);
    asset_client.mint(&sponsor, &500_0000000i128);

    client.create_pool(&1u64, &sponsor, &token_addr);
    client.deposit(&1u64, &sponsor, &token_addr, &500_0000000i128);

    // Try to sweep as non-admin should fail
    env.set_auths(&[]);
    let sweep_err = client.try_sweep(&1u64, &token_addr, &treasury);
    assert!(sweep_err.is_err());
}

#[test]
fn test_sweep_rejects_mismatched_token() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, _token_client) = create_token(&env, &token_admin);
    let (wrong_token_addr, _wrong_asset_client, _wrong_token_client) =
        create_token(&env, &token_admin);

    let sponsor = Address::generate(&env);
    asset_client.mint(&sponsor, &500_0000000i128);

    // Deposit with token_addr
    client.create_pool(&1u64, &sponsor, &token_addr);
    client.deposit(&1u64, &sponsor, &token_addr, &500_0000000i128);

    // Try to sweep with wrong token should fail
    let sweep_err = client.try_sweep(&1u64, &wrong_token_addr, &treasury);
    assert_eq!(sweep_err, Err(Ok(Error::TokenMismatch)));
}

#[test]
fn test_recover_withdraw_frozen_before_recoverable_after() {
    let env = Env::default();
    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    let treasury = Address::generate(&env);
    let recovery = Address::generate(&env);
    let contract_id = env.register(MaintenancePoolContract, ());
    let client = MaintenancePoolContractClient::new(&env, &contract_id);

    // Initialize with a recovery address
    env.mock_all_auths();
    client.initialize(
        &admin,
        &oracle,
        &treasury,
        &1_000u32,
        &Some(recovery.clone()),
    );

    // Deposit into pool
    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, token_client) = create_token(&env, &token_admin);
    let sponsor = Address::generate(&env);
    asset_client.mint(&sponsor, &10_000_000_000i128);
    client.create_pool(&42u64, &sponsor, &token_addr);
    client.deposit(&42u64, &sponsor, &token_addr, &10_000_000_000i128);

    // Simulate lost admin: clear auths
    env.set_auths(&[]);
    let maintainer = Address::generate(&env);
    let recipients = vec![&env, (maintainer.clone(), 10_000u32)];
    let err = client.try_withdraw(&42u64, &recipients, &1_000_000_000i128);
    assert!(err.is_err());

    // Recovery installs a new admin via the contract entrypoint.
    env.mock_all_auths();
    let new_admin = Address::generate(&env);
    client.recover_admin(&new_admin);
    // New admin withdraws successfully (mocked auth enables it)
    env.mock_all_auths();
    client.withdraw(&42u64, &recipients, &1_000_000_000i128);
    assert_eq!(token_client.balance(&maintainer), 900_000_000i128); // after 10% fee
}

#[test]
fn test_pause_blocks_deposit_and_withdraw_but_allows_reclaim_after_inactivity() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, token_client) = create_token(&env, &token_admin);
    let sponsor = Address::generate(&env);
    let maintainer = Address::generate(&env);
    asset_client.mint(&sponsor, &10_000_000_000i128);

    client.create_pool(&77u64, &sponsor, &token_addr);
    client.deposit(&77u64, &sponsor, &token_addr, &10_000_000_000i128);
    client.pause();
    assert!(client.is_paused_view());

    let deposit_err = client.try_deposit(&78u64, &sponsor, &token_addr, &1_000_000_000i128);
    assert_eq!(deposit_err, Err(Ok(Error::ContractPaused)));

    let recipients = vec![&env, (maintainer.clone(), 10_000u32)];
    let withdraw_err = client.try_withdraw(&77u64, &recipients, &1_000_000_000i128);
    assert_eq!(withdraw_err, Err(Ok(Error::ContractPaused)));

    env.ledger().set_timestamp(INACTIVITY_WINDOW + 1);
    client.reclaim_deposit(&77u64, &0u32, &sponsor);
    assert_eq!(token_client.balance(&sponsor), 10_000_000_000i128);
}

/// #346: `reclaim_deposit` compares with strict `<`
/// (`now < pool.last_withdraw_at + INACTIVITY_WINDOW`), so the window is
/// intended to be *inclusive* of its own boundary — a reclaim attempted at
/// exactly `last_withdraw_at + INACTIVITY_WINDOW` must succeed, not just one
/// second past it. This pins down that exact edge, which no prior test
/// exercised (the only success-path test used `INACTIVITY_WINDOW + 1`).
#[test]
fn test_reclaim_deposit_succeeds_exactly_at_inactivity_window_boundary() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, token_client) = create_token(&env, &token_admin);
    let sponsor = Address::generate(&env);
    asset_client.mint(&sponsor, &5_000_000_000i128);

    // Pool created at timestamp 0, so last_withdraw_at is initialized to 0
    // (no withdrawal has ever occurred).
    client.create_pool(&91u64, &sponsor, &token_addr);
    client.deposit(&91u64, &sponsor, &token_addr, &5_000_000_000i128);
    assert_eq!(client.get_pool(&91u64).last_withdraw_at, 0);

    // Exactly at the boundary: now == last_withdraw_at + INACTIVITY_WINDOW.
    env.ledger().set_timestamp(INACTIVITY_WINDOW);
    client.reclaim_deposit(&91u64, &0u32, &sponsor);
    assert_eq!(token_client.balance(&sponsor), 5_000_000_000i128);
}

/// Complements the exact-boundary success test above: one second before the
/// boundary, the window has not yet elapsed and the call must still reject.
#[test]
fn test_reclaim_deposit_rejects_one_second_before_inactivity_window_boundary() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, _token_client) = create_token(&env, &token_admin);
    let sponsor = Address::generate(&env);
    asset_client.mint(&sponsor, &5_000_000_000i128);

    client.create_pool(&92u64, &sponsor, &token_addr);
    client.deposit(&92u64, &sponsor, &token_addr, &5_000_000_000i128);

    env.ledger().set_timestamp(INACTIVITY_WINDOW - 1);
    let err = client.try_reclaim_deposit(&92u64, &0u32, &sponsor);
    assert_eq!(err, Err(Ok(Error::InactivityWindowNotElapsed)));
}

#[test]
fn test_reclaim_deposit_refunds_pro_rata_after_shared_withdrawals() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, token_client) = create_token(&env, &token_admin);
    let sponsor_a = Address::generate(&env);
    let sponsor_b = Address::generate(&env);
    asset_client.mint(&sponsor_a, &100_0000000i128);
    asset_client.mint(&sponsor_b, &100_0000000i128);

    client.create_pool(&93u64, &sponsor_a, &token_addr);
    client.deposit(&93u64, &sponsor_a, &token_addr, &100_0000000i128);
    client.deposit(&93u64, &sponsor_b, &token_addr, &100_0000000i128);

    let maintainer = Address::generate(&env);
    client.withdraw(
        &93u64,
        &vec![&env, (maintainer, 10_000u32)],
        &150_0000000i128,
    );
    assert_eq!(client.get_pool(&93u64).balance, 50_0000000i128);

    env.ledger().set_timestamp(INACTIVITY_WINDOW + 1);
    client.reclaim_deposit(&93u64, &0u32, &sponsor_a);
    assert_eq!(token_client.balance(&sponsor_a), 25_0000000i128);
    assert_eq!(client.get_pool(&93u64).balance, 25_0000000i128);

    client.reclaim_deposit(&93u64, &1u32, &sponsor_b);
    assert_eq!(token_client.balance(&sponsor_b), 25_0000000i128);
    assert_eq!(client.get_pool(&93u64).balance, 0);
}

#[test]
fn test_reclaim_deposit_refreshes_other_deposit_ttls() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, _token_client) = create_token(&env, &token_admin);
    let sponsor_a = Address::generate(&env);
    let sponsor_b = Address::generate(&env);
    asset_client.mint(&sponsor_a, &1_000i128);
    asset_client.mint(&sponsor_b, &1_000i128);

    let creator = Address::generate(&env);
    client.create_pool(&94u64, &creator, &token_addr);
    client.deposit(&94u64, &sponsor_a, &token_addr, &1_000i128);
    client.deposit(&94u64, &sponsor_b, &token_addr, &1_000i128);

    env.ledger().set_sequence_number(450_000);
    env.ledger().set_timestamp(INACTIVITY_WINDOW + 1);
    let ttl_before = deposit_ttl(&env, &client.address, 94, 1);
    assert!(ttl_before < 100_000);

    client.reclaim_deposit(&94u64, &0u32, &sponsor_a);

    assert!(deposit_ttl(&env, &client.address, 94, 1) >= 500_000);
    assert_eq!(client.get_deposit(&94u64, &1u32).sponsor, sponsor_b);
}

#[test]
fn test_unpause_restores_deposit() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, _token_client) = create_token(&env, &token_admin);
    let sponsor = Address::generate(&env);
    asset_client.mint(&sponsor, &2_000_000_000i128);

    client.pause();
    client.unpause();
    assert!(!client.is_paused_view());

    client.create_pool(&88u64, &sponsor, &token_addr);
    client.deposit(&88u64, &sponsor, &token_addr, &2_000_000_000i128);
    assert_eq!(client.get_pool(&88u64).balance, 2_000_000_000i128);
}

#[test]
fn test_deposit_rejects_when_deposit_count_would_overflow() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, _token_client) = create_token(&env, &token_admin);
    let sponsor = Address::generate(&env);
    asset_client.mint(&sponsor, &1_000i128);

    // Direct storage manipulation: set deposit_count to u32::MAX
    env.as_contract(&client.address, || {
        let pkey = DataKey::Pool(10u64);
        let pool = MaintenancePool {
            token: token_addr.clone(),
            creator: sponsor.clone(),
            balance: 0,
            total_deposited: 0,
            total_withdrawn: 0,
            created_at: env.ledger().timestamp(),
            deposit_count: u32::MAX,
            last_withdraw_at: 0,
        };
        env.storage().persistent().set(&pkey, &pool);
    });

    // The MAX_DEPOSITS cap rejects long before u32 overflow is reachable.
    let err = client.try_deposit(&10u64, &sponsor, &token_addr, &100i128);
    assert_eq!(err, Err(Ok(Error::TooManyDeposits)));
}

#[test]
fn test_deposit_rejects_beyond_max_deposits() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, _token_client) = create_token(&env, &token_admin);
    let creator = Address::generate(&env);
    client.create_pool(&11u64, &creator, &token_addr);

    for _ in 0..crate::MAX_DEPOSITS {
        let sponsor = Address::generate(&env);
        asset_client.mint(&sponsor, &1i128);
        client.deposit(&11u64, &sponsor, &token_addr, &1i128);
    }
    assert_eq!(client.get_pool(&11u64).deposit_count, crate::MAX_DEPOSITS);

    let one_too_many = Address::generate(&env);
    asset_client.mint(&one_too_many, &1i128);
    let err = client.try_deposit(&11u64, &one_too_many, &token_addr, &1i128);
    assert_eq!(err, Err(Ok(Error::TooManyDeposits)));
    assert_eq!(client.get_pool(&11u64).deposit_count, crate::MAX_DEPOSITS);

    // Other pools are unaffected.
    client.create_pool(&12u64, &one_too_many, &token_addr);
    client.deposit(&12u64, &one_too_many, &token_addr, &1i128);
}

#[test]
fn test_existing_sponsor_can_top_up_when_at_max_deposits_cap() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, _token_client) = create_token(&env, &token_admin);

    let first_sponsor = Address::generate(&env);
    asset_client.mint(&first_sponsor, &1_000i128);
    client.create_pool(&15u64, &first_sponsor, &token_addr);
    client.deposit(&15u64, &first_sponsor, &token_addr, &100i128);

    for _ in 1..crate::MAX_DEPOSITS {
        let extra = Address::generate(&env);
        asset_client.mint(&extra, &10i128);
        client.deposit(&15u64, &extra, &token_addr, &10i128);
    }
    assert_eq!(client.get_pool(&15u64).deposit_count, crate::MAX_DEPOSITS);

    // Existing sponsor topping up must succeed and not increase deposit_count
    client.deposit(&15u64, &first_sponsor, &token_addr, &200i128);
    assert_eq!(client.get_pool(&15u64).deposit_count, crate::MAX_DEPOSITS);
    assert_eq!(client.get_deposit(&15u64, &0u32).amount, 300i128);
    assert_eq!(
        client.get_pool(&15u64).balance,
        100i128 + 49 * 10i128 + 200i128
    );
}

#[test]
fn test_deposit_aggregates_multiple_deposits_from_same_sponsor() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, _token_client) = create_token(&env, &token_admin);
    let sponsor = Address::generate(&env);
    asset_client.mint(&sponsor, &1_000i128);

    client.create_pool(&16u64, &sponsor, &token_addr);
    client.deposit(&16u64, &sponsor, &token_addr, &100i128);
    let pool = client.get_pool(&16u64);
    assert_eq!(pool.deposit_count, 1);
    assert_eq!(pool.balance, 100i128);
    assert_eq!(pool.total_deposited, 100i128);

    client.deposit(&16u64, &sponsor, &token_addr, &250i128);
    let pool = client.get_pool(&16u64);
    assert_eq!(pool.deposit_count, 1);
    assert_eq!(pool.balance, 350i128);
    assert_eq!(pool.total_deposited, 350i128);

    let deposit = client.get_deposit(&16u64, &0u32);
    assert_eq!(deposit.amount, 350i128);
    assert_eq!(deposit.sponsor, sponsor);
}

// ─── upgrade (issue #246) ────────────────────────────────────────────────────

#[test]
fn test_upgrade_requires_admin_auth() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);
    let hash = native_wasm_hash(&env);

    // No auths at all: the admin's require_auth must fail.
    env.set_auths(&[]);
    assert!(client.try_upgrade(&hash).is_err());

    // A non-admin signing the call is rejected too.
    let attacker = Address::generate(&env);
    let result = client
        .mock_auths(&[soroban_sdk::testutils::MockAuth {
            address: &attacker,
            invoke: &soroban_sdk::testutils::MockAuthInvoke {
                contract: &client.address,
                fn_name: "upgrade",
                args: soroban_sdk::IntoVal::into_val(&(hash.clone(),), &env),
                sub_invokes: &[],
            },
        }])
        .try_upgrade(&hash);
    assert!(result.is_err());
}

#[test]
fn test_upgrade_requires_explicit_idempotent_migration() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    // Simulate an initialized v1 instance before upgrading to this code.
    env.as_contract(&client.address, || {
        env.storage().instance().set(&DataKey::Version, &1u32);
    });
    assert_eq!(client.get_version(), 1);

    client.upgrade(&native_wasm_hash(&env));
    assert_eq!(client.get_version(), 1);
    client.migrate(&1u32);
    assert_eq!(client.get_version(), CONTRACT_VERSION);
    client.migrate(&1u32);
    assert_eq!(client.get_version(), CONTRACT_VERSION);
}

#[test]
fn test_migrate_requires_admin_and_matching_source_version() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    // Simulate a mid-upgrade state: stored version is 1 (post-upgrade WASM
    // hasn't called migrate yet). This lets us test the version-mismatch
    // guard without hitting the idempotent "already at CONTRACT_VERSION" path.
    env.as_contract(&client.address, || {
        env.storage().instance().set(&DataKey::Version, &1u32);
    });

    // No auth: admin's require_auth must fire.
    env.set_auths(&[]);
    assert!(client.try_migrate(&1u32).is_err());

    // Wrong from_version (0 ≠ stored 1): must be rejected.
    env.mock_all_auths();
    assert_eq!(client.try_migrate(&0u32), Err(Ok(Error::InvalidVersion)));
}

#[test]
fn test_upgrade_rejects_unknown_wasm_hash() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    // A hash that was never uploaded must make the host reject the upgrade.
    let bogus = BytesN::from_array(&env, &[7u8; 32]);
    assert!(client.try_upgrade(&bogus).is_err());
    assert_eq!(client.get_version(), CONTRACT_VERSION);
}

/// Maintenance pools are long-lived, so an upgrade must not disturb a pool's
/// accumulated state: every Deposit sub-record stays readable and the pool
/// keeps accepting deposits and withdrawals afterwards.
#[test]
fn test_upgrade_preserves_pool_with_multiple_deposits() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, treasury, client) = setup(&env); // 10% fee

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, token_client) = create_token(&env, &token_admin);
    let sponsors = [
        Address::generate(&env),
        Address::generate(&env),
        Address::generate(&env),
    ];
    let amounts = [1_000i128, 2_000i128, 3_000i128];
    client.create_pool(&246u64, &sponsors[0], &token_addr);
    for (sponsor, amount) in sponsors.iter().zip(amounts) {
        asset_client.mint(sponsor, &amount);
        client.deposit(&246u64, sponsor, &token_addr, &amount);
    }

    let pool_before = client.get_pool(&246u64);
    assert_eq!(pool_before.deposit_count, 3);
    assert_eq!(pool_before.balance, 6_000i128);

    client.upgrade(&native_wasm_hash(&env));

    // Pool and every Deposit record are unchanged.
    assert_eq!(client.get_pool(&246u64), pool_before);
    for (i, (sponsor, amount)) in sponsors.iter().zip(amounts).enumerate() {
        let d = client.get_deposit(&246u64, &(i as u32));
        assert_eq!(&d.sponsor, sponsor);
        assert_eq!(d.amount, amount);
    }

    // And the pool is still fully functional.
    let late_sponsor = Address::generate(&env);
    asset_client.mint(&late_sponsor, &500i128);
    client.deposit(&246u64, &late_sponsor, &token_addr, &500i128);
    assert_eq!(client.get_pool(&246u64).deposit_count, 4);
    assert_eq!(client.get_deposit(&246u64, &3u32).sponsor, late_sponsor);

    let maintainer = Address::generate(&env);
    client.withdraw(
        &246u64,
        &vec![&env, (maintainer.clone(), 10_000u32)],
        &1_000i128,
    );
    let pool_after = client.get_pool(&246u64);
    assert_eq!(pool_after.balance, 5_500i128);
    assert_eq!(pool_after.total_withdrawn, 1_000i128);
    assert_eq!(
        token_client.balance(&maintainer) + token_client.balance(&treasury),
        1_000i128
    );
}

#[test]
fn test_set_oracle_requires_admin_auth() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    env.set_auths(&[]);
    let new_oracle = Address::generate(&env);
    let result = client.try_set_oracle(&new_oracle);
    assert!(result.is_err());
}

/// #962: the outgoing oracle's own authorization is required too, mirroring
/// the two-party requirement `set_admin` already applies to admin rotation,
/// so a compromised admin alone cannot silently swap the oracle.
#[test]
fn test_set_oracle_requires_old_oracle_auth() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let old_oracle = client.get_oracle();
    let new_oracle = Address::generate(&env);
    client.set_oracle(&new_oracle);

    let auths = env.auths();
    assert!(auths.iter().any(|(addr, _)| *addr == old_oracle));
}

#[test]
fn test_set_oracle_rotates_oracle_used_by_withdraw() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let old_oracle = client.get_oracle();
    let new_oracle = Address::generate(&env);
    client.set_oracle(&new_oracle);
    assert_eq!(client.get_oracle(), new_oracle);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, _token_client) = create_token(&env, &token_admin);
    let sponsor = Address::generate(&env);
    asset_client.mint(&sponsor, &100_0000000i128);
    client.create_pool(&7u64, &sponsor, &token_addr);
    client.deposit(&7u64, &sponsor, &token_addr, &100_0000000i128);

    let maintainer = Address::generate(&env);
    client.withdraw(
        &7u64,
        &vec![&env, (maintainer.clone(), 10_000u32)],
        &50_0000000i128,
    );

    // withdraw now requires the rotated oracle's authorization, not the old one's.
    let auths = env.auths();
    assert!(auths.iter().any(|(addr, _)| *addr == new_oracle));
    assert!(!auths.iter().any(|(addr, _)| *addr == old_oracle));
}

#[test]
fn test_set_treasury_requires_admin_auth() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, treasury, client) = setup(&env);

    env.set_auths(&[]);
    let new_treasury = Address::generate(&env);
    let result = client.try_set_treasury(&new_treasury);
    assert!(result.is_err());
    assert_eq!(client.get_treasury(), treasury);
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
    client.create_pool(&253u64, &sponsor, &token_addr);
    client.deposit(&253u64, &sponsor, &token_addr, &10_000_000_000i128);

    let maintainer = Address::generate(&env);
    client.withdraw(
        &253u64,
        &vec![&env, (maintainer.clone(), 10_000u32)],
        &200_0000000i128,
    );

    // 10% fee lands on the new treasury, none on the old one.
    assert_eq!(token_client.balance(&new_treasury), 20_0000000i128);
    assert_eq!(token_client.balance(&old_treasury), 0i128);
    assert_eq!(token_client.balance(&maintainer), 180_0000000i128);
}

// ── Issue #313: get_deposit / reclaim_deposit with a nonexistent deposit index ─

#[test]
fn test_get_deposit_nonexistent_index_returns_deposit_not_found() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, _token_client) = create_token(&env, &token_admin);
    let sponsor = Address::generate(&env);
    asset_client.mint(&sponsor, &1_000_0000000i128);

    // Create a pool with exactly one deposit at index 0.
    client.create_pool(&301u64, &sponsor, &token_addr);
    client.deposit(&301u64, &sponsor, &token_addr, &100_0000000i128);

    // Index 1 does not exist — must return DepositNotFound.
    let err = client.try_get_deposit(&301u64, &1u32);
    assert_eq!(err, Err(Ok(Error::DepositNotFound)));
}

#[test]
fn test_reclaim_deposit_nonexistent_index_returns_deposit_not_found() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, _token_client) = create_token(&env, &token_admin);
    let sponsor = Address::generate(&env);
    asset_client.mint(&sponsor, &1_000_0000000i128);

    // Create a pool with exactly one deposit at index 0.
    client.create_pool(&302u64, &sponsor, &token_addr);
    client.deposit(&302u64, &sponsor, &token_addr, &100_0000000i128);

    // Advance past the inactivity window so timing is not the rejection reason.
    env.ledger().set_timestamp(INACTIVITY_WINDOW + 1);

    // Index 1 does not exist — must return DepositNotFound.
    let err = client.try_reclaim_deposit(&302u64, &1u32, &sponsor);
    assert_eq!(err, Err(Ok(Error::DepositNotFound)));
}

// ── Issue #316: reclaim_deposit requires the sponsor's own authorization ──────

#[test]
fn test_reclaim_deposit_requires_sponsor_auth() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, _token_client) = create_token(&env, &token_admin);
    let sponsor = Address::generate(&env);
    asset_client.mint(&sponsor, &1_000_0000000i128);

    client.create_pool(&303u64, &sponsor, &token_addr);
    client.deposit(&303u64, &sponsor, &token_addr, &100_0000000i128);

    // Advance past the inactivity window so the timing guard is satisfied.
    env.ledger().set_timestamp(INACTIVITY_WINDOW + 1);

    // Strip all auths — the call must be rejected without the sponsor's signature.
    env.set_auths(&[]);
    let err = client.try_reclaim_deposit(&303u64, &0u32, &sponsor);
    assert!(
        err.is_err(),
        "reclaim_deposit must require the sponsor's own authorization"
    );
}

// ── Regression #479: reclaim_deposit second call ─────────────────────────────

#[test]
fn test_reclaim_deposit_second_call_rejected_with_already_reclaimed() {
    // Regression for #479: reclaim_deposit must mark the deposit as reclaimed
    // so a second call on the same index is rejected rather than draining other
    // sponsors' funds.
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, token_client) = create_token(&env, &token_admin);
    let sponsor = Address::generate(&env);
    asset_client.mint(&sponsor, &1_000_0000000i128);

    client.create_pool(&500u64, &sponsor, &token_addr);
    client.deposit(&500u64, &sponsor, &token_addr, &100_0000000i128);

    env.ledger().set_timestamp(INACTIVITY_WINDOW + 1);

    // First reclaim must succeed and transfer the deposit amount.
    client.reclaim_deposit(&500u64, &0u32, &sponsor);
    assert_eq!(token_client.balance(&sponsor), 1_000_0000000i128);

    // Second reclaim on the same index must be rejected.
    let err = client.try_reclaim_deposit(&500u64, &0u32, &sponsor);
    assert_eq!(err, Err(Ok(Error::AlreadyReclaimed)));
}

// ── Regression #472 (closed #308) ─────────────────────────────────────────
// initialize must reject treasury == contract address with InvalidTreasury.
// No mock_all_auths() — admin + oracle auth is meaningful to the test.
#[test]
fn test_initialize_rejects_treasury_equal_to_contract_address() {
    let env = Env::default();
    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    let contract_id = env.register(MaintenancePoolContract, ());
    let client = MaintenancePoolContractClient::new(&env, &contract_id);

    env.mock_all_auths();
    // Pass the contract's own address as treasury — must be rejected.
    let err = client.try_initialize(&admin, &oracle, &contract_id, &1_000u32, &None);
    assert_eq!(err, Err(Ok(Error::InvalidTreasury)));
}

// ── Regression #329: sweep must reject the contract's own address as recipient ─

#[test]
fn test_sweep_rejects_contract_as_recipient() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, token_client) = create_token(&env, &token_admin);
    let sponsor = Address::generate(&env);
    let contract_addr = client.address.clone();

    asset_client.mint(&sponsor, &1_000_0000000i128);
    client.create_pool(&400u64, &sponsor, &token_addr);
    client.deposit(&400u64, &sponsor, &token_addr, &500_0000000i128);
    // Create surplus so sweep has something to do.
    token_client.transfer(&sponsor, &contract_addr, &100_0000000i128);

    // Sweeping to the contract itself must be rejected.
    let err = client.try_sweep(&400u64, &token_addr, &contract_addr);
    assert_eq!(err, Err(Ok(Error::InvalidTreasury)));
}

// ── Regression #838: withdraw must reject the contract's own address as recipient

#[test]
fn test_withdraw_rejects_contract_as_recipient_with_self_payout() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, token_client) = create_token(&env, &token_admin);
    let sponsor = Address::generate(&env);
    let contract_addr = client.address.clone();

    asset_client.mint(&sponsor, &1_000_0000000i128);
    client.create_pool(&401u64, &sponsor, &token_addr);
    client.deposit(&401u64, &sponsor, &token_addr, &1_000_0000000i128);

    // Naming the contract itself as a recipient (alongside a legitimate one)
    // must be rejected before any funds move.
    let maintainer = Address::generate(&env);
    let recipients = vec![
        &env,
        (contract_addr.clone(), 5_000u32),
        (maintainer.clone(), 5_000u32),
    ];
    let err = client.try_withdraw(&401u64, &recipients, &200_0000000i128);
    assert_eq!(err, Err(Ok(Error::SelfPayout)));

    // Pool bookkeeping and token balances are untouched.
    let pool = client.get_pool(&401u64);
    assert_eq!(pool.balance, 1_000_0000000i128);
    assert_eq!(pool.total_withdrawn, 0i128);
    assert_eq!(token_client.balance(&contract_addr), 1_000_0000000i128);
    assert_eq!(token_client.balance(&maintainer), 0i128);
    assert_eq!(token_client.balance(&treasury), 0i128);
}

// ── Regression #249: set_admin ───────────────────────────────────────────────

#[test]
fn test_set_admin_rotates_admin() {
    let env = Env::default();
    env.mock_all_auths();
    let (old_admin, _treasury, client) = setup(&env);

    let new_admin = Address::generate(&env);
    client.set_admin(&new_admin);

    assert_eq!(client.get_admin(), new_admin);
    assert_ne!(client.get_admin(), old_admin);
}

#[test]
fn test_set_admin_rejects_non_admin_caller() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let new_admin = Address::generate(&env);
    env.set_auths(&[]);
    let err = client.try_set_admin(&new_admin);
    assert!(err.is_err());
}

#[test]
fn test_set_admin_requires_new_admin_auth() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let new_admin = Address::generate(&env);
    // set_admin requires both the current admin AND the incoming admin to sign.
    // With full mock_all_auths this succeeds; without it must fail.
    env.set_auths(&[]);
    let err = client.try_set_admin(&new_admin);
    assert!(err.is_err());
}

// ── Regression #44: withdraw must reject zero and negative amounts ────────────

#[test]
fn test_withdraw_rejects_zero_amount() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, _token_client) = create_token(&env, &token_admin);
    let sponsor = Address::generate(&env);
    asset_client.mint(&sponsor, &500_0000000i128);
    client.create_pool(&401u64, &sponsor, &token_addr);
    client.deposit(&401u64, &sponsor, &token_addr, &500_0000000i128);

    let maintainer = Address::generate(&env);
    let recipients = vec![&env, (maintainer.clone(), 10_000u32)];
    let err = client.try_withdraw(&401u64, &recipients, &0i128);
    assert_eq!(err, Err(Ok(Error::InvalidAmount)));
}

#[test]
fn test_withdraw_rejects_negative_amount() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, _token_client) = create_token(&env, &token_admin);
    let sponsor = Address::generate(&env);
    asset_client.mint(&sponsor, &500_0000000i128);
    client.create_pool(&402u64, &sponsor, &token_addr);
    client.deposit(&402u64, &sponsor, &token_addr, &500_0000000i128);

    let maintainer = Address::generate(&env);
    let recipients = vec![&env, (maintainer.clone(), 10_000u32)];
    let err = client.try_withdraw(&402u64, &recipients, &-1i128);
    assert_eq!(err, Err(Ok(Error::InvalidAmount)));
}

#[test]
fn test_keep_alive_succeeds_on_existing_pool() {
    // Regression for #476: keep_alive must not error on a valid pool.
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, _) = create_token(&env, &token_admin);
    let sponsor = Address::generate(&env);
    asset_client.mint(&sponsor, &100_0000000i128);
    client.create_pool(&600u64, &sponsor, &token_addr);
    client.deposit(&600u64, &sponsor, &token_addr, &100_0000000i128);

    // keep_alive is permissionless and must return Ok(()).
    client.keep_alive(&600u64);
}

#[test]
fn test_keep_alive_fails_on_nonexistent_pool() {
    // Regression for #476: keep_alive on an unknown pool_id must return PoolNotFound.
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let err = client.try_keep_alive(&9999u64);
    assert_eq!(err, Err(Ok(Error::PoolNotFound)));
}

// ── Regression #341: initialize must reject treasury == contract address ──────

#[test]
fn test_initialize_rejects_treasury_as_contract_address() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    let contract_id = env.register(MaintenancePoolContract, ());
    let client = MaintenancePoolContractClient::new(&env, &contract_id);

    // treasury == contract_id should return InvalidTreasury.
    let err = client.try_initialize(&admin, &oracle, &contract_id, &1_000u32, &None);
    assert_eq!(err, Err(Ok(Error::InvalidTreasury)));
}

#[test]
fn test_initialize_rejects_max_fee_bps() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    let treasury = Address::generate(&env);
    let contract_id = env.register(MaintenancePoolContract, ());
    let client = MaintenancePoolContractClient::new(&env, &contract_id);

    // fee_bps == 10_001 (> BPS_DENOMINATOR 10_000) should fail.
    let err = client.try_initialize(&admin, &oracle, &treasury, &10_001u32, &None);
    assert_eq!(err, Err(Ok(Error::InvalidFee)));
    let err = client.try_keep_alive(&9999u64);
    assert_eq!(err, Err(Ok(Error::PoolNotFound)));
}

#[contract]
pub struct MockFeeOnTransferToken;

#[contractimpl]
impl MockFeeOnTransferToken {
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

    pub fn transfer(env: Env, from: Address, to: Address, amount: i128) {
        let fee_rate_key = soroban_sdk::Symbol::new(&env, "fee_rate");
        let fee_rate: i128 = env.storage().instance().get(&fee_rate_key).unwrap_or(10); // default 10%
        let fee = (amount * fee_rate) / 100;
        let received = amount - fee;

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
        if received > 0 {
            env.storage()
                .persistent()
                .set(&(to_key, to), &(to_bal + received));
        }
    }

    pub fn set_fee_rate(env: Env, fee_rate: i128) {
        let fee_rate_key = soroban_sdk::Symbol::new(&env, "fee_rate");
        env.storage().instance().set(&fee_rate_key, &fee_rate);
    }
}

#[test]
fn test_deposit_credits_actual_received_with_fee_on_transfer_token() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let token_addr = env.register(MockFeeOnTransferToken, ());
    let token_client = MockFeeOnTransferTokenClient::new(&env, &token_addr);

    let sponsor = Address::generate(&env);
    token_client.mint(&sponsor, &1_000i128);

    // Default fee rate is 10%, so depositing 1000 sends 1000 but contract receives 900.
    client.create_pool(&100u64, &sponsor, &token_addr);
    client.deposit(&100u64, &sponsor, &token_addr, &1_000i128);

    // Bookkeeping must record actual_received (900), not requested amount (1000).
    let pool = client.get_pool(&100u64);
    assert_eq!(pool.balance, 900i128);
    assert_eq!(pool.total_deposited, 900i128);
    assert_eq!(token_client.balance(&client.address), 900i128);

    let deposit = client.get_deposit(&100u64, &0u32);
    assert_eq!(deposit.amount, 900i128);
    assert_eq!(deposit.sponsor, sponsor);
}

#[test]
fn test_deposit_rejects_zero_received_with_fee_on_transfer_token() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let token_addr = env.register(MockFeeOnTransferToken, ());
    let token_client = MockFeeOnTransferTokenClient::new(&env, &token_addr);

    let sponsor = Address::generate(&env);
    token_client.mint(&sponsor, &1_000i128);

    // Set 100% transfer fee -> 0 received
    token_client.set_fee_rate(&100i128);

    client.create_pool(&101u64, &sponsor, &token_addr);
    let err = client.try_deposit(&101u64, &sponsor, &token_addr, &500i128);
    assert_eq!(err, Err(Ok(Error::InvalidAmount)));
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

// ── Regression: issue #836 ────────────────────────────────────────────────────

#[test]
fn test_withdraw_rejects_invalid_split() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, token_client) = create_token(&env, &token_admin);
    let sponsor = Address::generate(&env);
    asset_client.mint(&sponsor, &100_0000000i128);
    client.create_pool(&836u64, &sponsor, &token_addr);
    client.deposit(&836u64, &sponsor, &token_addr, &100_0000000i128);

    let a = Address::generate(&env);
    let b = Address::generate(&env);
    let amount = 10_0000000i128;

    // bps sum below 10000
    let under = vec![&env, (a.clone(), 5_000u32), (b.clone(), 4_999u32)];
    assert_eq!(
        client.try_withdraw(&836u64, &under, &amount),
        Err(Ok(Error::InvalidSplit))
    );

    // bps sum above 10000
    let over = vec![&env, (a.clone(), 5_000u32), (b.clone(), 5_001u32)];
    assert_eq!(
        client.try_withdraw(&836u64, &over, &amount),
        Err(Ok(Error::InvalidSplit))
    );

    // empty recipient list
    let empty: soroban_sdk::Vec<(Address, u32)> = vec![&env];
    assert_eq!(
        client.try_withdraw(&836u64, &empty, &amount),
        Err(Ok(Error::InvalidSplit))
    );

    // duplicate recipient address
    let dup = vec![&env, (a.clone(), 5_000u32), (a.clone(), 5_000u32)];
    assert_eq!(
        client.try_withdraw(&836u64, &dup, &amount),
        Err(Ok(Error::InvalidSplit))
    );

    // Rejected withdrawals leave the pool and recipients untouched.
    let pool = client.get_pool(&836u64);
    assert_eq!(pool.balance, 100_0000000i128);
    assert_eq!(pool.total_withdrawn, 0);
    assert_eq!(token_client.balance(&a), 0);
    assert_eq!(token_client.balance(&b), 0);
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

// #968: no test previously exercised the explicit create_pool -> deposit ->
// withdraw lifecycle (as opposed to the legacy implicit-pool-creation path
// that a first `deposit` call still supports).
#[test]
fn test_create_pool_then_deposit_withdraw_lifecycle() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, token_client) = create_token(&env, &token_admin);
    let creator = Address::generate(&env);
    let sponsor = Address::generate(&env);
    asset_client.mint(&sponsor, &1_000_0000000i128);

    client.create_pool(&900u64, &creator, &token_addr);
    let pool = client.get_pool(&900u64);
    assert_eq!(pool.balance, 0);
    assert_eq!(pool.deposit_count, 0);
    assert_eq!(pool.token, token_addr);

    // A pool_id that already exists via create_pool cannot be created again.
    let err = client.try_create_pool(&900u64, &creator, &token_addr);
    assert_eq!(err, Err(Ok(Error::PoolAlreadyExists)));

    client.deposit(&900u64, &sponsor, &token_addr, &1_000_0000000i128);
    let pool = client.get_pool(&900u64);
    assert_eq!(pool.balance, 1_000_0000000i128);
    assert_eq!(pool.total_deposited, 1_000_0000000i128);
    assert_eq!(pool.deposit_count, 1);

    let maintainer = Address::generate(&env);
    client.withdraw(
        &900u64,
        &vec![&env, (maintainer.clone(), 10_000u32)],
        &200_0000000i128,
    );

    // 10% fee -> 20_0000000 to treasury, 180_0000000 to maintainer.
    assert_eq!(token_client.balance(&maintainer), 180_0000000i128);
    assert_eq!(token_client.balance(&treasury), 20_0000000i128);
    let pool = client.get_pool(&900u64);
    assert_eq!(pool.balance, 800_0000000i128);
    assert_eq!(pool.total_withdrawn, 200_0000000i128);
}

// #969: no dedicated test previously covered `deposit` rejecting a token
// mismatch on a pool created via the explicit `create_pool` entrypoint
// (only the legacy implicit-creation path was covered, by
// test_deposit_rejects_token_mismatch above).
#[test]
fn test_create_pool_then_deposit_rejects_token_mismatch() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (pool_token, pool_asset, _pool_client) = create_token(&env, &token_admin);
    let (other_token, asset_client, _other_client) = create_token(&env, &token_admin);
    let creator = Address::generate(&env);
    let sponsor = Address::generate(&env);
    pool_asset.mint(&sponsor, &1_000i128);
    asset_client.mint(&sponsor, &1_000i128);

    client.create_pool(&968u64, &creator, &pool_token);
    client.deposit(&968u64, &sponsor, &pool_token, &1_000i128);
    assert_eq!(
        client.try_deposit(&968u64, &sponsor, &other_token, &1_000i128),
        Err(Ok(Error::TokenMismatch)),
    );
}

// ── Regression: issue #971 ────────────────────────────────────────────────────

/// #971: when only one non-zero deposit remains in a pool, `reclaim_deposit`
/// takes the `is_sole_remaining` branch (lib.rs ~655-670) and pays out the
/// entire pool balance rather than a rounded pro-rata share. Two sponsors
/// deposit unequal amounts; the first reclaims, leaving the second as the
/// sole remaining depositor, whose reclaim must receive the full remaining
/// pool balance.
#[test]
fn test_reclaim_deposit_sole_remaining_sponsor_receives_full_pool_balance() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, token_client) = create_token(&env, &token_admin);
    let sponsor_a = Address::generate(&env);
    let sponsor_b = Address::generate(&env);
    asset_client.mint(&sponsor_a, &60_0000000i128);
    asset_client.mint(&sponsor_b, &40_0000000i128);
    let creator = Address::generate(&env);

    client.create_pool(&971u64, &creator, &token_addr);
    client.deposit(&971u64, &sponsor_a, &token_addr, &60_0000000i128);
    client.deposit(&971u64, &sponsor_b, &token_addr, &40_0000000i128);

    env.ledger().set_timestamp(INACTIVITY_WINDOW + 1);
    client.reclaim_deposit(&971u64, &0u32, &sponsor_a);
    assert_eq!(token_client.balance(&sponsor_a), 60_0000000i128);

    let remaining_balance = client.get_pool(&971u64).balance;
    assert_eq!(remaining_balance, 40_0000000i128);
    client.reclaim_deposit(&971u64, &1u32, &sponsor_b);
    assert_eq!(token_client.balance(&sponsor_b), remaining_balance);
    assert_eq!(client.get_pool(&971u64).balance, 0);
}

// ── Regression #976: migrate is a no-op retry once already at CONTRACT_VERSION ─

#[test]
fn test_migrate_idempotent_when_already_at_current_version() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    assert_eq!(client.get_version(), CONTRACT_VERSION);
    client.migrate(&CONTRACT_VERSION);
    assert_eq!(client.get_version(), CONTRACT_VERSION);
}

// ── #965: deposit into a pool that was never created ─────────────────────────

#[test]
fn test_deposit_rejects_pool_not_created() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, _token_client) = create_token(&env, &token_admin);
    let sponsor = Address::generate(&env);
    asset_client.mint(&sponsor, &1_000i128);
    assert_eq!(
        client.try_deposit(&965u64, &sponsor, &token_addr, &1_000i128),
        Err(Ok(Error::PoolNotFound)),
    );
}

// ── Regression: issue #970 ────────────────────────────────────────────────────

/// #970: pro-rata reclaim math with more than one sponsor remaining. Three
/// sponsors deposit different amounts, the oracle partially withdraws, and
/// the first sponsor to reclaim (while the other two still hold non-zero
/// deposits) must receive exactly `pool.balance * deposit.amount /
/// total_unreclaimed`.
#[test]
fn test_reclaim_deposit_pro_rata_with_three_sponsors() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, token_client) = create_token(&env, &token_admin);
    let sponsor_a = Address::generate(&env);
    let sponsor_b = Address::generate(&env);
    let sponsor_c = Address::generate(&env);
    asset_client.mint(&sponsor_a, &100_0000000i128);
    asset_client.mint(&sponsor_b, &200_0000000i128);
    asset_client.mint(&sponsor_c, &300_0000000i128);
    let creator = Address::generate(&env);

    client.create_pool(&970u64, &creator, &token_addr);
    client.deposit(&970u64, &sponsor_a, &token_addr, &100_0000000i128);
    client.deposit(&970u64, &sponsor_b, &token_addr, &200_0000000i128);
    client.deposit(&970u64, &sponsor_c, &token_addr, &300_0000000i128);

    let maintainer = Address::generate(&env);
    client.withdraw(
        &970u64,
        &vec![&env, (maintainer, 10_000u32)],
        &60_0000000i128,
    );
    let pool_balance = client.get_pool(&970u64).balance;
    assert_eq!(pool_balance, 540_0000000i128);

    env.ledger().set_timestamp(INACTIVITY_WINDOW + 1);
    client.reclaim_deposit(&970u64, &0u32, &sponsor_a);
    let expected = pool_balance * 100_0000000i128 / 600_0000000i128;
    assert_eq!(expected, 90_0000000i128);
    assert_eq!(token_client.balance(&sponsor_a), expected);
    assert_eq!(client.get_pool(&970u64).balance, pool_balance - expected);
}

// ── Regression #980: set_fee_bps round-trips through validate_fee_change's
// per-step limit (MAX_FEE_CHANGE_BPS), reaching a target only via multiple
// steps when a single step would exceed it ──────────────────────────────────

#[test]
fn test_set_fee_bps_round_trip_respects_step_limit() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    let treasury = Address::generate(&env);
    let contract_id = env.register(MaintenancePoolContract, ());
    let client = MaintenancePoolContractClient::new(&env, &contract_id);
    client.initialize(&admin, &oracle, &treasury, &0u32, &None);

    // A single step of 600 bps exceeds MAX_FEE_CHANGE_BPS (500), even though
    // the target itself is under the MAX_FEE_BPS ceiling (1000).
    let err = client.try_set_fee_bps(&600u32);
    assert_eq!(err, Err(Ok(Error::InvalidFee)));
    assert_eq!(client.get_fee_bps(), 0u32);

    // The same target is reachable in two steps, each within the limit.
    client.set_fee_bps(&500u32);
    assert_eq!(client.get_fee_bps(), 500u32);
    client.set_fee_bps(&600u32);
    assert_eq!(client.get_fee_bps(), 600u32);
}

// ── #967: set_withdraw_cap setting and clearing the cap ──────────────────────

#[test]
fn test_set_withdraw_cap_sets_and_clears() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    client.set_withdraw_cap(&Some(2_500u32));
    assert_eq!(client.get_withdraw_cap(), Some(2_500u32));
    client.set_withdraw_cap(&None);
    assert_eq!(client.get_withdraw_cap(), None);
}

// #978: get_pool_created_at must return the timestamp the pool was created at.
#[test]
fn test_get_pool_created_at_matches_creation_timestamp() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);
    let token_admin = Address::generate(&env);
    let (token_addr, _asset_client, _token_client) = create_token(&env, &token_admin);
    let creator = Address::generate(&env);

    env.ledger().set_timestamp(12_345);
    client.create_pool(&978u64, &creator, &token_addr);

    assert_eq!(client.get_pool_created_at(&978u64), 12_345);
    assert_eq!(client.get_pool(&978u64).created_at, 12_345);
}

// ── Regression: issue #963 ────────────────────────────────────────────────────

/// #963: a fee-on-transfer token must credit the actual amount received when
/// a sponsor tops up an *existing* deposit (the `existing_index` accumulate
/// branch in `deposit`), not just on a sponsor's first deposit into a pool.
#[test]
fn test_deposit_top_up_credits_actual_received_with_fee_on_transfer_token() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);
    let token_addr = env.register(MockFeeOnTransferToken, ());
    let token_client = MockFeeOnTransferTokenClient::new(&env, &token_addr);
    let sponsor = Address::generate(&env);
    let creator = Address::generate(&env);
    token_client.mint(&sponsor, &2_000i128);

    client.create_pool(&963u64, &creator, &token_addr);
    client.deposit(&963u64, &sponsor, &token_addr, &1_000i128);
    client.deposit(&963u64, &sponsor, &token_addr, &1_000i128);

    assert_eq!(client.get_pool(&963u64).balance, 1_800);
    assert_eq!(client.get_pool(&963u64).total_deposited, 1_800);
    assert_eq!(client.get_deposit(&963u64, &0u32).amount, 1_800);
}

#[test]
fn test_set_withdraw_cap_rejects_above_denominator() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let err = client.try_set_withdraw_cap(&Some(10_001u32));
    assert_eq!(err, Err(Ok(Error::InvalidFee)));
    assert_eq!(client.get_withdraw_cap(), None);
}

// #959: `withdraw` must reject a recipient list that names the treasury
// address, the same way it already rejects the contract's own address as a
// recipient (see test_withdraw_rejects_contract_as_recipient_with_self_payout
// above) — otherwise the treasury would receive both the protocol fee and a
// recipient share. `mergefi_common::compute_split` already guards against
// this (see contracts/common/src/split.rs), and this test pins that
// behavior from the maintenance-pool entrypoint.
#[test]
fn test_withdraw_rejects_treasury_as_recipient() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, token_client) = create_token(&env, &token_admin);
    let sponsor = Address::generate(&env);
    asset_client.mint(&sponsor, &1_000_0000000i128);
    client.create_pool(&902u64, &sponsor, &token_addr);
    client.deposit(&902u64, &sponsor, &token_addr, &1_000_0000000i128);

    let maintainer = Address::generate(&env);
    let recipients = vec![
        &env,
        (treasury.clone(), 5_000u32),
        (maintainer.clone(), 5_000u32),
    ];
    let err = client.try_withdraw(&902u64, &recipients, &200_0000000i128);
    assert_eq!(err, Err(Ok(Error::SelfPayout)));

    // Pool bookkeeping and token balances are untouched.
    let pool = client.get_pool(&902u64);
    assert_eq!(pool.balance, 1_000_0000000i128);
    assert_eq!(pool.total_withdrawn, 0i128);
    assert_eq!(token_client.balance(&maintainer), 0i128);
    assert_eq!(token_client.balance(&treasury), 0i128);
}

#[test]
fn test_set_withdraw_cap_requires_admin_auth() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    env.set_auths(&[]);
    let result = client.try_set_withdraw_cap(&Some(1_000u32));
    assert!(result.is_err());
}

// ── #966: withdraw respecting a configured WithdrawCapBps ────────────────────

#[test]
fn test_withdraw_respects_withdraw_cap() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, _token_client) = create_token(&env, &token_admin);
    let creator = Address::generate(&env);
    let sponsor = Address::generate(&env);
    asset_client.mint(&sponsor, &1_000_000i128);

    client.create_pool(&966u64, &creator, &token_addr);
    client.deposit(&966u64, &sponsor, &token_addr, &1_000_000i128);
    client.set_withdraw_cap(&Some(5_000u32));

    let recipient = Address::generate(&env);
    let recipients = vec![&env, (recipient.clone(), 10_000u32)];
    client.withdraw(&966u64, &recipients, &400_000i128);
    assert_eq!(client.get_pool(&966u64).balance, 600_000i128);

    assert_eq!(
        client.try_withdraw(&966u64, &recipients, &350_000i128),
        Err(Ok(Error::WithdrawCapExceeded)),
    );

    client.set_withdraw_cap(&None);
    client.withdraw(&966u64, &recipients, &500_000i128);
    assert_eq!(client.get_pool(&966u64).balance, 100_000i128);
}

// #975: migrate must reject from_version = 0 with InvalidVersion rather than
// silently reporting CONTRACT_VERSION without performing an actual migration.
#[test]
fn test_migrate_rejects_from_version_zero() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    env.as_contract(&client.address, || {
        env.storage().instance().set(&DataKey::Version, &1u32);
    });
    assert_eq!(client.try_migrate(&0u32), Err(Ok(Error::InvalidVersion)));
}

#[test]
fn test_withdraw_cap_amount_rounds_to_zero_for_small_balance() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, _token_client) = create_token(&env, &token_admin);
    let sponsor = Address::generate(&env);
    asset_client.mint(&sponsor, &1i128);

    client.create_pool(&967u64, &sponsor, &token_addr);
    client.deposit(&967u64, &sponsor, &token_addr, &1i128);

    // 1 bps of a balance of 1 integer-divides down to a cap_amount of 0, so
    // any positive withdrawal is rejected.
    client.set_withdraw_cap(&Some(1u32));

    let recipient = Address::generate(&env);
    let recipients = vec![&env, (recipient, 10_000u32)];
    let err = client.try_withdraw(&967u64, &recipients, &1i128);
    assert_eq!(err, Err(Ok(Error::WithdrawCapExceeded)));
}

// ── close_pool tests (#953) ───────────────────────────────────────────────────

#[test]
fn test_close_pool_blocks_deposit_and_withdraw() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, _token_client) = create_token(&env, &token_admin);
    let sponsor = Address::generate(&env);
    asset_client.mint(&sponsor, &1_000_000i128);

    client.create_pool(&1u64, &sponsor, &token_addr);
    client.deposit(&1u64, &sponsor, &token_addr, &100_000i128);

    // Close the pool.
    client.close_pool(&1u64);
    assert!(client.is_pool_closed_view(&1u64));

    // Deposit must be rejected.
    asset_client.mint(&sponsor, &1_000i128);
    assert_eq!(
        client.try_deposit(&1u64, &sponsor, &token_addr, &1_000i128),
        Err(Ok(Error::PoolClosed)),
    );

    // Withdraw (oracle draw) must be rejected.
    let recipient = Address::generate(&env);
    let recipients = vec![&env, (recipient, 10_000u32)];
    assert_eq!(
        client.try_withdraw(&1u64, &recipients, &1_000i128),
        Err(Ok(Error::PoolClosed)),
    );
}

#[test]
fn test_close_pool_still_allows_reclaim_after_inactivity() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, _token_client) = create_token(&env, &token_admin);
    let sponsor = Address::generate(&env);
    asset_client.mint(&sponsor, &500_000i128);

    client.create_pool(&2u64, &sponsor, &token_addr);
    client.deposit(&2u64, &sponsor, &token_addr, &500_000i128);
    client.close_pool(&2u64);

    // Advance past the inactivity window.
    env.ledger().with_mut(|l| {
        l.timestamp = l.timestamp + INACTIVITY_WINDOW + 1;
    });

    // reclaim_deposit should still succeed on a closed pool.
    client.reclaim_deposit(&2u64, &0u32, &sponsor);
    assert_eq!(client.get_pool(&2u64).balance, 0);
}

#[test]
fn test_close_pool_rejects_double_close() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, _asset_client, _token_client) = create_token(&env, &token_admin);
    let sponsor = Address::generate(&env);

    client.create_pool(&3u64, &sponsor, &token_addr);
    client.close_pool(&3u64);

    assert_eq!(
        client.try_close_pool(&3u64),
        Err(Ok(Error::PoolAlreadyClosed)),
    );
}

#[test]
fn test_close_pool_rejects_nonexistent_pool() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    assert_eq!(client.try_close_pool(&999u64), Err(Ok(Error::PoolNotFound)),);
}

#[test]
fn test_close_pool_emits_event() {
    let env = Env::default();
    env.mock_all_auths();
    let (admin, _treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, _asset_client, _token_client) = create_token(&env, &token_admin);
    let sponsor = Address::generate(&env);

    client.create_pool(&4u64, &sponsor, &token_addr);
    client.close_pool(&4u64);

    assert_event(
        &env,
        &client.address,
        PoolClosedEvent {
            pool_id: 4u64,
            admin,
        },
    );
}
// ── get_pool_count / pool_exists (#947) ──────────────────────────────────────

#[test]
fn test_get_pool_count_starts_at_zero() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);
    assert_eq!(client.get_pool_count(), 0u64);
}

#[test]
fn test_get_pool_count_increments_with_each_create_pool() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);
    let creator = Address::generate(&env);
    let token_admin = Address::generate(&env);
    let (token_addr, _asset_client, _token_client) = create_token(&env, &token_admin);

    client.create_pool(&1u64, &creator, &token_addr);
    assert_eq!(client.get_pool_count(), 1u64);
    client.create_pool(&2u64, &creator, &token_addr);
    assert_eq!(client.get_pool_count(), 2u64);
    client.create_pool(&99u64, &creator, &token_addr);
    assert_eq!(client.get_pool_count(), 3u64);
}

// ── get_pool_creator / creator field (#952) ───────────────────────────────────

#[test]
fn test_create_pool_stores_creator_in_pool_struct() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);
    let token_admin = Address::generate(&env);
    let (token_addr, _asset_client, _token_client) = create_token(&env, &token_admin);
    let creator = Address::generate(&env);

    client.create_pool(&1u64, &creator, &token_addr);

    let pool = client.get_pool(&1u64);
    assert_eq!(pool.creator, creator);
}

#[test]
fn test_get_pool_creator_returns_creator_address() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);
    let token_admin = Address::generate(&env);
    let (token_addr, _asset_client, _token_client) = create_token(&env, &token_admin);
    let creator = Address::generate(&env);

    client.create_pool(&1u64, &creator, &token_addr);
    assert_eq!(client.get_pool_creator(&1u64), creator);
}

#[test]
fn test_pool_exists_returns_false_before_creation() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);
    assert!(!client.pool_exists(&42u64));
}

#[test]
fn test_pool_exists_returns_true_after_creation() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);
    let creator = Address::generate(&env);
    let token_admin = Address::generate(&env);
    let (token_addr, _asset_client, _token_client) = create_token(&env, &token_admin);

    client.create_pool(&42u64, &creator, &token_addr);
    assert!(client.pool_exists(&42u64));
}

#[test]
fn test_get_pool_creator_panics_for_unknown_pool() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);
    assert_eq!(
        client.try_get_pool_creator(&999u64),
        Err(Ok(Error::PoolNotFound))
    );
}

#[test]
fn test_is_pool_closed_view_returns_false_before_close() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, _asset_client, _token_client) = create_token(&env, &token_admin);
    let sponsor = Address::generate(&env);

    client.create_pool(&5u64, &sponsor, &token_addr);
    assert!(!client.is_pool_closed_view(&5u64));
}

#[test]
fn test_different_pools_store_different_creators() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);
    let token_admin = Address::generate(&env);
    let (token_addr, _asset_client, _token_client) = create_token(&env, &token_admin);
    let creator_a = Address::generate(&env);
    let creator_b = Address::generate(&env);

    client.create_pool(&10u64, &creator_a, &token_addr);
    client.create_pool(&20u64, &creator_b, &token_addr);

    assert_eq!(client.get_pool_creator(&10u64), creator_a);
    assert_eq!(client.get_pool_creator(&20u64), creator_b);
}

// ── Issue #977: get_deposit_index returns None for unknown sponsor ────────────

#[test]
fn test_get_deposit_index_returns_none_for_unknown_sponsor() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, _token_client) = create_token(&env, &token_admin);
    let sponsor_a = Address::generate(&env);
    let sponsor_b = Address::generate(&env);

    asset_client.mint(&sponsor_a, &100_0000000i128);
    client.create_pool(&1u64, &sponsor_a, &token_addr);
    client.deposit(&1u64, &sponsor_a, &token_addr, &100_0000000i128);

    // sponsor_b never deposited — must get Ok(None)
    assert_eq!(client.get_deposit_index(&1u64, &sponsor_b), None);
}

#[test]
fn test_get_deposit_index_returns_some_for_known_sponsor() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, _token_client) = create_token(&env, &token_admin);
    let sponsor_a = Address::generate(&env);

    asset_client.mint(&sponsor_a, &100_0000000i128);
    client.create_pool(&2u64, &sponsor_a, &token_addr);
    client.deposit(&2u64, &sponsor_a, &token_addr, &100_0000000i128);

    // sponsor_a is at index 0
    assert_eq!(client.get_deposit_index(&2u64, &sponsor_a), Some(0u32));
}

// ── Issue #981: withdraw sets last_withdraw_at to the current ledger timestamp

#[test]
fn test_withdraw_updates_last_withdraw_at() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, _token_client) = create_token(&env, &token_admin);
    let sponsor = Address::generate(&env);
    asset_client.mint(&sponsor, &1_000_0000000i128);
    client.create_pool(&1u64, &sponsor, &token_addr);
    client.deposit(&1u64, &sponsor, &token_addr, &1_000_0000000i128);

    // last_withdraw_at should be 0 before any withdrawal.
    assert_eq!(client.get_pool(&1u64).last_withdraw_at, 0u64);

    let expected_ts = 99_999u64;
    env.ledger().set_timestamp(expected_ts);

    let maintainer = Address::generate(&env);
    client.withdraw(
        &1u64,
        &vec![&env, (maintainer, 10_000u32)],
        &100_0000000i128,
    );

    assert_eq!(client.get_pool(&1u64).last_withdraw_at, expected_ts);
}

// ── Issue #982: event topics contain correct values for indexer filtering ─────

#[test]
fn test_pool_created_event_topics() {
    let env = Env::default();
    env.mock_all_auths();
    let contract_id = env.register(MaintenancePoolContract, ());
    let client = MaintenancePoolContractClient::new(&env, &contract_id);
    let Actors {
        admin,
        oracle,
        treasury,
    } = Actors::generate(&env);
    client.initialize(&admin, &oracle, &treasury, &500u32, &None);

    let token_admin = Address::generate(&env);
    let (token_addr, _asset_client, _token_client) = create_token(&env, &token_admin);
    let creator = Address::generate(&env);

    env.ledger().set_timestamp(1_000u64);
    client.create_pool(&7u64, &creator, &token_addr);

    assert_event(
        &env,
        &contract_id,
        PoolCreated {
            pool_id: 7,
            sponsor: creator.clone(),
            token: token_addr.clone(),
            created_at: 1_000,
            creator: creator.clone(),
        },
    );
}

#[test]
fn test_pool_deposited_event_topics() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, _token_client) = create_token(&env, &token_admin);
    let sponsor = Address::generate(&env);
    asset_client.mint(&sponsor, &500_0000000i128);

    client.create_pool(&8u64, &sponsor, &token_addr);
    client.deposit(&8u64, &sponsor, &token_addr, &500_0000000i128);

    let contract_id = client.address.clone();
    assert_event(
        &env,
        &contract_id,
        PoolDeposited {
            pool_id: 8,
            sponsor: sponsor.clone(),
            token: token_addr.clone(),
            amount: 500_0000000,
            balance: 500_0000000,
        },
    );
}

#[test]
fn test_pool_withdrawn_event_topics() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, _token_client) = create_token(&env, &token_admin);
    let sponsor = Address::generate(&env);
    asset_client.mint(&sponsor, &1_000_0000000i128);
    client.create_pool(&9u64, &sponsor, &token_addr);
    client.deposit(&9u64, &sponsor, &token_addr, &1_000_0000000i128);

    let maintainer = Address::generate(&env);
    // 10% fee (1_000 bps from setup) on 100_0000000 → fee = 10_0000000
    client.withdraw(
        &9u64,
        &vec![&env, (maintainer.clone(), 10_000u32)],
        &100_0000000i128,
    );

    let contract_id = client.address.clone();
    assert_event(
        &env,
        &contract_id,
        PoolWithdrawn {
            pool_id: 9,
            amount: 100_0000000,
            fee: 10_0000000,
            treasury: treasury.clone(),
        },
    );
    assert_event(
        &env,
        &contract_id,
        PoolPaidTo {
            pool_id: 9,
            recipient: maintainer.clone(),
            amount: 90_0000000,
        },
    );
}

// ── Long-Run Invariant Fuzzing (#538) ──────────────────────────────────────────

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

fn assert_maintenance_pool_invariants(
    client: &MaintenancePoolContractClient,
    token_client: &token::Client,
    token_addr: &Address,
    tracked_pools: &[u64],
    reclaimed_amounts: &[i128],
) {
    let mut total_pools_balance: i128 = 0;

    for (idx, &pool_id) in tracked_pools.iter().enumerate() {
        if let Ok(Ok(pool)) = client.try_get_pool(&pool_id) {
            if pool.token == *token_addr {
                // Invariant 1: Non-negative balance and lifetime counters
                assert!(pool.balance >= 0, "Pool {} balance {} < 0", pool_id, pool.balance);
                assert!(pool.total_deposited >= 0, "Pool {} total_deposited < 0", pool_id);
                assert!(pool.total_withdrawn >= 0, "Pool {} total_withdrawn < 0", pool_id);

                // Invariant 2: Bookkeeping consistency
                // balance == total_deposited - total_withdrawn - reclaimed_amount
                let reclaimed = reclaimed_amounts[idx];
                let expected_balance = pool
                    .total_deposited
                    .checked_sub(pool.total_withdrawn)
                    .and_then(|b| b.checked_sub(reclaimed))
                    .expect("bookkeeping underflow");

                assert_eq!(
                    pool.balance, expected_balance,
                    "Pool {} balance {} does not match expected total_deposited ({}) - total_withdrawn ({}) - reclaimed ({}) = {}",
                    pool_id, pool.balance, pool.total_deposited, pool.total_withdrawn, reclaimed, expected_balance
                );

                // Invariant 3: Deposit records match total_deposited
                let mut sum_deposits: i128 = 0;
                for d_idx in 0..pool.deposit_count {
                    if let Ok(Ok(deposit)) = client.try_get_deposit(&pool_id, &d_idx) {
                        assert!(deposit.amount > 0, "Deposit amount must be positive");
                        sum_deposits = sum_deposits
                            .checked_add(deposit.amount)
                            .expect("deposit sum overflow");
                    } else {
                        panic!("Missing deposit {} for pool {}", d_idx, pool_id);
                    }
                }
                assert_eq!(
                    sum_deposits, pool.total_deposited,
                    "Pool {} deposit sum {} does not match recorded total_deposited {}",
                    pool_id, sum_deposits, pool.total_deposited
                );

                total_pools_balance = total_pools_balance
                    .checked_add(pool.balance)
                    .expect("total pools balance overflow");
            }
        }
    }

    // Invariant 4: On-chain contract token balance covers all pool balances
    let contract_balance = token_client.balance(&client.address);
    assert!(
        contract_balance >= total_pools_balance,
        "Solvency violation: contract balance {} < total pools balance {}",
        contract_balance,
        total_pools_balance
    );
    assert_eq!(
        contract_balance, total_pools_balance,
        "Exact balance mismatch: contract balance {} != total pools balance {}",
        contract_balance,
        total_pools_balance
    );
}

#[test]
fn test_maintenance_pool_invariant_fuzzing() {
    let env = Env::default();
    env.mock_all_auths();
    let (_admin, _treasury, client) = setup(&env);

    let token_admin = Address::generate(&env);
    let (token_addr, asset_client, token_client) = create_token(&env, &token_admin);

    let sponsor1 = Address::generate(&env);
    let sponsor2 = Address::generate(&env);
    let sponsor3 = Address::generate(&env);
    let maintainer = Address::generate(&env);

    asset_client.mint(&sponsor1, &100_000_000_000i128);
    asset_client.mint(&sponsor2, &100_000_000_000i128);
    asset_client.mint(&sponsor3, &100_000_000_000i128);

    let sponsors = [&sponsor1, &sponsor2, &sponsor3];

    let tracked_pools = [501u64, 502u64, 503u64, 504u64];
    let mut reclaimed_amounts = [0i128, 0i128, 0i128, 0i128];

    let mut rng = SimpleRng::new(54321);

    // Run 300 randomized actions across deposit, withdraw, reclaim, and time advance
    for _ in 0..300 {
        let action = rng.next_range(0, 4);
        match action {
            0 => {
                // Deposit
                let pool_idx = rng.next_range(0, (tracked_pools.len() - 1) as u32) as usize;
                let pool_id = tracked_pools[pool_idx];
                let sponsor_idx = rng.next_range(0, (sponsors.len() - 1) as u32) as usize;
                let sponsor = sponsors[sponsor_idx];
                let amount = rng.next_range(500, 50_000) as i128;
                let _ = client.try_deposit(&pool_id, sponsor, &token_addr, &amount);
            }
            1 => {
                // Withdraw
                let pool_idx = rng.next_range(0, (tracked_pools.len() - 1) as u32) as usize;
                let pool_id = tracked_pools[pool_idx];
                if let Ok(Ok(pool)) = client.try_get_pool(&pool_id) {
                    if pool.balance > 0 {
                        let amount = rng.next_range(1, pool.balance.min(25_000) as u32) as i128;
                        let _ = client.try_withdraw(&pool_id, &maintainer, &amount);
                    }
                }
            }
            2 => {
                // Reclaim deposit
                let pool_idx = rng.next_range(0, (tracked_pools.len() - 1) as u32) as usize;
                let pool_id = tracked_pools[pool_idx];
                if let Ok(Ok(pool)) = client.try_get_pool(&pool_id) {
                    if pool.deposit_count > 0 {
                        let dep_idx = rng.next_range(0, pool.deposit_count - 1);
                        if let Ok(Ok(dep)) = client.try_get_deposit(&pool_id, &dep_idx) {
                            let res = client.try_reclaim_deposit(&pool_id, &dep_idx, &dep.sponsor);
                            if res.is_ok() {
                                reclaimed_amounts[pool_idx] = reclaimed_amounts[pool_idx]
                                    .checked_add(dep.amount)
                                    .expect("reclaim sum overflow");
                            }
                        }
                    }
                }
            }
            3 => {
                // Advance time (approaching or past INACTIVITY_WINDOW)
                let delta = rng.next_range(1_000, INACTIVITY_WINDOW as u32 / 2) as u64;
                env.ledger().set_timestamp(env.ledger().timestamp() + delta);
            }
            4 => {
                // Keep alive
                let pool_idx = rng.next_range(0, (tracked_pools.len() - 1) as u32) as usize;
                let pool_id = tracked_pools[pool_idx];
                let _ = client.try_keep_alive(&pool_id);
            }
            _ => unreachable!(),
        }

        // Verify all invariants after every single operation
        assert_maintenance_pool_invariants(
            &client,
            &token_client,
            &token_addr,
            &tracked_pools,
            &reclaimed_amounts,
        );
    }
}
