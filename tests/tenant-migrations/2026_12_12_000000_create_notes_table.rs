use laravel::db::Transaction;

/// The notes, in each organization's own database, where no `organizations` table is there for
/// a foreign key.
pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("notes", |table| {
            table.id();
            table.big_integer("organization_id").index();
            table.string("body");
            table.timestamps();
        })
        .await
}
