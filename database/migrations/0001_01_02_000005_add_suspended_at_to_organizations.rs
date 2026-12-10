use laravel::db::Transaction;

/// When an organization was suspended, which `IdentifyOrganization` refuses until it's
/// unsuspended.
pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .alter("organizations", |table| {
            table.timestamp("suspended_at").nullable();
        })
        .await
}
