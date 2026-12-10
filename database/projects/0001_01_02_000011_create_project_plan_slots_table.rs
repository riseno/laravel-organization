use laravel::db::Transaction;

/// The places in its organization's plan that a project create or restore claims before it
/// writes, one row each, so one that finds every place claimed fails with `PlanLimitReached`
/// instead of the project's own write failing on `(organization_id, plan_slot)`. Trashing or
/// deleting the project frees its claim; one whose write never came is free again after a minute.
pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("project_plan_slots", |table| {
            table
                .foreign_id("organization_id")
                .constrained()
                .cascade_on_delete();
            table.big_integer("slot");
            table.timestamp("claimed_at");

            table.unique(["organization_id", "slot"]);
        })
        .await
}
