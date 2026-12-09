use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("notes", |table| {
            table.id();
            table.foreign_id("organization_id").constrained().cascade_on_delete();
            table.text("body");
            table.timestamps();
        })
        .await
}
