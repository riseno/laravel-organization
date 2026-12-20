use laravel::db::Transaction;

/// Ledgers, whose model in `tests/scoping.rs` names its table with capitals.
pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("Ledgers", |table| {
            table.id();
            table.big_integer("organization_id");
            table.string("entry");
        })
        .await
}
