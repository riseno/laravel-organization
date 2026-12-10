use laravel::db::Transaction;

/// A member's role at one level: the organization's row makes them a member, and a project's
/// row overrides that role in the project.
pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("memberships", |table| {
            table.id();
            table
                .foreign_id("organization_id")
                .constrained()
                .cascade_on_delete();
            table.big_integer("user_id");
            table.string("level").length(32);
            table.big_integer("tenant_id");
            table.string("role").length(64);
            table.timestamps();

            table.unique(["user_id", "level", "tenant_id"]);
            table.index(["organization_id", "user_id"]);
        })
        .await
}
