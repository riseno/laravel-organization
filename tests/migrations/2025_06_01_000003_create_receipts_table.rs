use laravel::db::Transaction;

/// Receipts, whose model in `tests/concurrency.rs` has a `creating` hook of its own.
pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("receipts", |table| {
            table.id();
            table.foreign_id("organization_id").constrained().cascade_on_delete();
            table.string("number");
            table.timestamps();
        })
        .await
}
