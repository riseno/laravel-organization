use laravel::db::Transaction;

/// Each organization's data key, made the first time `encrypter()` asks for it and encrypted with
/// `APP_KEY`, one row each. It goes with the organization's row, at a purge, so what the key
/// encrypted can't be read again.
pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("organization_keys", |table| {
            table
                .foreign_id("organization_id")
                .unique()
                .constrained()
                .cascade_on_delete();
            table.text("key");
            table.timestamp("created_at");
        })
        .await
}
