use laravel::db::Transaction;

/// Dated before the package was written, as an application's migrations may be: the package's,
/// named `0001_01_02_*`, still run first, after the framework's `0001_01_01_*`.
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
        .await
}
