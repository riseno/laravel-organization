use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("projects", |table| {
            table.id();
            table
                .foreign_id("organization_id")
                .constrained()
                .cascade_on_delete();
            table.big_integer("owner_id").index();
            table.string("name");
            table.string("slug");
            table.json("settings").default("{}");
            table.soft_deletes();
            table.timestamps();

            table.unique(["organization_id", "slug"]);
        })
        .await
}
