use laravel::db::Transaction;

/// The organization's sensitive actions: impersonation, role changes, ownership transfers and
/// removals, with who did them, to whom, and from where.
pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("organization_audit", |table| {
            table.id();
            table
                .foreign_id("organization_id")
                .constrained()
                .cascade_on_delete();
            table.string("action").length(64);
            table.big_integer("actor_id").nullable();
            table.big_integer("target_id").nullable();
            table.json("details").default("{}");
            table.string("ip").length(45).nullable();
            table.timestamp("created_at");

            table.index(["organization_id", "created_at"]);
        })
        .await
}
