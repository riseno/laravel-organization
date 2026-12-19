use laravel::db::Transaction;

/// The employees, a plain model's, in each organization's own database.
pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("employees", |table| {
            table.id();
            table.string("email");
            table.timestamps();
        })
        .await
}
