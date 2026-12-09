use laravel::db::Transaction;

/// An application's own level below projects.
pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("environments", |table| {
            table.id();
            table.foreign_id("organization_id").constrained().cascade_on_delete();
            table.foreign_id("project_id").constrained().cascade_on_delete();
            table.big_integer("owner_id");
            table.string("name");
            table.string("slug");
            table.json("settings").default("{}");
            table.soft_deletes();
            table.timestamps();

            table.unique(["project_id", "slug"]);
        })
        .await
}
