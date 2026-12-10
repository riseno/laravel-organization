use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("organizations", |table| {
            table.id();
            // The application's users table, which a package can't name in a foreign key.
            table.big_integer("owner_id").index();
            table.string("name");
            table.string("slug").unique();
            table.boolean("personal").default(false);
            table.string("domain").nullable().unique();
            table.json("settings").default("{}");
            table.soft_deletes();
            table.timestamps();
        })
        .await
}
