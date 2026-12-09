use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("invoices", |table| {
            table.id();
            table.foreign_id("organization_id").constrained().cascade_on_delete();
            table.big_integer("user_id").nullable();
            table.string("number");
            table.boolean("paid").default(false);
            table.timestamps();
        })
        .await?;
    tx.schema()
        .create("tasks", |table| {
            table.id();
            table.foreign_id("project_id").constrained().cascade_on_delete();
            table.string("title");
            table.timestamps();
        })
        .await
}
