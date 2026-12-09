use laravel::db::Transaction;

/// Row-level security on the tasks, a project model's, on PostgreSQL.
pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    laravel_organization::rls::enable(tx, "tasks").await
}
