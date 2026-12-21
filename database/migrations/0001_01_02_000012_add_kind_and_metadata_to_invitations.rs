use laravel::db::{self, Transaction};

/// What an invitation is, `email`, `link` or `code`, and the application's own data for it, as the
/// person a code is for. An invitation from before is an email invitation when it has an address,
/// else a link.
pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .alter("invitations", |table| {
            table.string("kind").length(16).default("link");
            table.json("metadata").nullable();
        })
        .await?;
    db::query!(tx, "UPDATE invitations SET kind = 'email' WHERE email IS NOT NULL")
        .update()
        .await?;
    Ok(())
}
