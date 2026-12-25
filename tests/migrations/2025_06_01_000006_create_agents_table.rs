use laravel::db::Transaction;

/// Agents, the members `tests/current.rs` signs in to their organization in a shared database.
pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("agents", |table| {
            table.id();
            table.big_integer("organization_id");
            table.string("email");
            table.string("password");
            table.string("remember_token").nullable();
        })
        .await
}
