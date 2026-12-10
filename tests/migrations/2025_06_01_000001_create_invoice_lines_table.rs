use laravel::db::Transaction;

/// Lines of an invoice, whose foreign key doesn't cascade, so purging an organization has to
/// delete them before the invoices.
pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("invoice_lines", |table| {
            table.id();
            table.foreign_id("organization_id").constrained();
            table.foreign_id("invoice_id").constrained();
            table.string("description");
            table.timestamps();
        })
        .await
}
