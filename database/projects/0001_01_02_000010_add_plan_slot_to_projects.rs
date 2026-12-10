use laravel::db::Transaction;

/// The place a project not trashed takes among those its organization's plan allows, unique in the
/// organization, so the database refuses a project past the limit even when two servers create it
/// at once. `NULL` while trashed, or while the plan doesn't limit projects. Projects from before
/// keep `NULL`, and count all the same.
pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .alter("projects", |table| {
            table.big_integer("plan_slot").nullable();
            table.unique(["organization_id", "plan_slot"]);
        })
        .await
}
