//! Verifies the schema from Rust. `#[sqlx::test]` creates a throwaway database per test,
//! applies everything in `migrations/`, and drops it afterwards. Needs DATABASE_URL to
//! point at a role that can create databases (docker-compose.yml sets one up).

use portracker_server::db;
use sqlx::PgPool;

/// `#[sqlx::test]` hands us an empty throwaway database, so apply the schema first.
async fn prepare(pool: &PgPool) -> sqlx::Result<()> {
    db::migrate_db(pool)
        .await
        .map_err(|e| sqlx::Error::Protocol(format!("migration failed: {e}")))
}

/// Inserts a user plus one Plaid item, returning (user_id, item_id).
async fn seed_user_and_item(
    pool: &PgPool,
    email: &str,
    plaid_item_id: &str,
) -> sqlx::Result<(String, String)> {
    let user_id: String = sqlx::query_scalar(
        "INSERT INTO users (email, password_hash) VALUES ($1, 'x') RETURNING id::text",
    )
    .bind(email)
    .fetch_one(pool)
    .await?;

    let item_id: String = sqlx::query_scalar(
        "INSERT INTO plaid_items (user_id, plaid_item_id, access_token_enc)
         VALUES ($1::uuid, $2, '\\x00'::bytea) RETURNING id::text",
    )
    .bind(&user_id)
    .bind(plaid_item_id)
    .fetch_one(pool)
    .await?;

    Ok((user_id, item_id))
}

async fn insert_account(
    pool: &PgPool,
    user_id: &str,
    item_id: &str,
    plaid_account_id: &str,
) -> sqlx::Result<String> {
    sqlx::query_scalar(
        "INSERT INTO accounts (user_id, item_id, plaid_account_id, name, plaid_type, tab)
         VALUES ($1::uuid, $2::uuid, $3, 'Liquid Fund', 'investment', 'investment')
         RETURNING id::text",
    )
    .bind(user_id)
    .bind(item_id)
    .bind(plaid_account_id)
    .fetch_one(pool)
    .await
}

/// Real rows from the debugging session: only cash that crosses the account boundary
/// counts as an external flow. SPAXX sweeps and reinvested dividends are internal.
#[sqlx::test]
async fn external_flows_exclude_internal_movements(pool: PgPool) -> sqlx::Result<()> {
    prepare(&pool).await?;
    let (user_id, item_id) = seed_user_and_item(&pool, "t@example.com", "item-1").await?;
    let account_id = insert_account(&pool, &user_id, &item_id, "acct-1").await?;

    let rows = [
        ("t1", "2026-10-21", "16500", "cash", "withdrawal"),
        ("t2", "2026-10-21", "-16500", "sell", "sell"),
        ("t3", "2026-10-30", "-43.42", "cash", "dividend"),
        ("t4", "2026-10-30", "43.42", "buy", "buy"),
        ("t5", "2026-10-26", "-625", "cash", "contribution"),
    ];
    for (id, date, amount, kind, subtype) in rows {
        sqlx::query(
            "INSERT INTO investment_transactions
               (plaid_investment_transaction_id, account_id, date, amount, type, subtype)
             VALUES ($1, $2::uuid, $3::date, $4::numeric, $5, $6)",
        )
        .bind(id)
        .bind(&account_id)
        .bind(date)
        .bind(amount)
        .bind(kind)
        .bind(subtype)
        .execute(&pool)
        .await?;
    }

    let flows: Vec<String> =
        sqlx::query_scalar("SELECT flow_in::text FROM external_flows ORDER BY flow_date")
            .fetch_all(&pool)
            .await?;

    // Withdrawal leaves (-), contribution arrives (+); nothing else counts.
    assert_eq!(flows, vec!["-16500.0000", "625.0000"]);
    Ok(())
}

/// An account must belong to the same user as its Plaid item (composite foreign key).
#[sqlx::test]
async fn account_cannot_attach_to_another_users_item(pool: PgPool) -> sqlx::Result<()> {
    prepare(&pool).await?;
    let (_user_a, item_a) = seed_user_and_item(&pool, "a@example.com", "item-a").await?;
    let (user_b, _item_b) = seed_user_and_item(&pool, "b@example.com", "item-b").await?;

    let err = insert_account(&pool, &user_b, &item_a, "acct-bad")
        .await
        .expect_err("cross-user account must be rejected");

    let code = err
        .as_database_error()
        .and_then(|e| e.code().map(|c| c.to_string()));
    assert_eq!(
        code.as_deref(),
        Some("23503"),
        "expected foreign_key_violation"
    );
    Ok(())
}

/// Emails are case-insensitive (CITEXT).
#[sqlx::test]
async fn duplicate_email_is_rejected_case_insensitively(pool: PgPool) -> sqlx::Result<()> {
    prepare(&pool).await?;
    seed_user_and_item(&pool, "Me@Example.com", "item-1").await?;
    let err =
        sqlx::query("INSERT INTO users (email, password_hash) VALUES ('me@example.com', 'x')")
            .execute(&pool)
            .await
            .expect_err("duplicate email must be rejected");
    let code = err
        .as_database_error()
        .and_then(|e| e.code().map(|c| c.to_string()));
    assert_eq!(code.as_deref(), Some("23505"), "expected unique_violation");
    Ok(())
}
