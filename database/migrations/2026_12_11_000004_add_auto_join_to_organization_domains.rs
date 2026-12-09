use laravel::db::Transaction;

/// The role a user with a verified address at a verified domain joins the organization with, and
/// whether they join by themselves once their address is verified.
pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .alter("organization_domains", |table| {
            table.string("auto_join_role").length(64).nullable();
            table.boolean("auto_join_at_signup").default(false);
        })
        .await
}
