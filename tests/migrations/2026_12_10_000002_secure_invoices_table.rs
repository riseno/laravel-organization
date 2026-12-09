use laravel::db::Transaction;

/// Row-level security on the invoices, on PostgreSQL. It lets every row through until a request
/// sets its organization, so it changes nothing for the apps that don't turn it on.
pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    laravel_organization::rls::enable(tx, "invoices").await
}
