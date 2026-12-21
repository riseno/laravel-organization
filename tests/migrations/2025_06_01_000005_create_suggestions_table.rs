use laravel::db::Transaction;

/// Suggestions, whose model in `tests/scoping.rs` has a column named after the scoped `invoices`.
pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("suggestions", |table| {
            table.id();
            table.big_integer("organization_id");
            table.string("invoices");
        })
        .await
}
