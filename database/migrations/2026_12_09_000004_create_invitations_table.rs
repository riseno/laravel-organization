use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("invitations", |table| {
            table.id();
            table
                .foreign_id("organization_id")
                .constrained()
                .cascade_on_delete();
            // `NULL` for a link that anyone holding it may accept.
            table.string("email").nullable();
            table.string("role").length(64);
            table.string("token").length(64).unique();
            table.big_integer("invited_by").nullable();
            table.integer("uses").default(0);
            table.timestamp("expires_at").nullable();
            table.timestamp("accepted_at").nullable();
            table.timestamp("declined_at").nullable();
            table.timestamp("revoked_at").nullable();
            table.timestamps();

            table.index(["organization_id", "email"]);
        })
        .await
}
