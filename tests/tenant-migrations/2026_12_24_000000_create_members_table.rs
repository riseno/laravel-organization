use laravel::db::Transaction;

/// The members `tests/current.rs` signs in, in each organization's own database.
pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("members", |table| {
            table.id();
            table.string("email");
            table.string("password");
            table.string("remember_token").nullable();
        })
        .await
}
